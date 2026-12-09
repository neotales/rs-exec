//! Integration tests for portable `.vrun` scripts.

#![cfg(unix)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use neotales_exec::{CommandView, add_logger, which};
use neotales_exec_script::{
    DEFAULT_EXTENSION, Error, Runner, Script, Value, parse_args, split_args,
};

fn unique_temp_dir(prefix: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "{prefix}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos())
    ))
}

#[test]
fn parses_quotes_comments_continuations_and_errors() {
    let script = Script::parse(
        r#"
        # leading comment
        export VAR="TEST"
        echo 'literal $VAR' "expanded $VAR" \
            trailing
        "#,
    )
    .expect("parses");
    assert_eq!(script.statements.len(), 2);

    let err = Script::parse("echo 'unterminated").expect_err("unterminated single quote");
    assert!(matches!(err, Error::Parse { line: 1, .. }));

    let err = Script::parse("(echo hi").expect_err("unclosed paren");
    assert!(matches!(err, Error::Parse { line: 1, .. }));

    let err = Script::parse("echo hi >").expect_err("missing redirect target");
    assert!(matches!(err, Error::Parse { .. }));
}

#[test]
fn export_and_variable_expansion_respect_quotes() {
    let output = Runner::new()
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .output(
            r#"
            export VAR="TEST"
            export GREETING="hello $VAR"
            export LITERAL='raw $VAR'
            printf '%s|%s|%s|%s' "$VAR" "$GREETING" "$LITERAL" "${UNSET:-fallback}"
            "#,
        )
        .expect("run");

    assert!(output.is_ok());
    assert_eq!(output.text(), "TEST|hello TEST|raw $VAR|fallback");
    assert_eq!(output.env.get("VAR").map(String::as_str), Some("TEST"));
    assert_eq!(
        output.env.get("GREETING").map(String::as_str),
        Some("hello TEST")
    );
    assert_eq!(
        output.env.get("LITERAL").map(String::as_str),
        Some("raw $VAR")
    );
}

#[test]
fn dotenv_loads_variables_relative_to_current_dir() {
    let dir = unique_temp_dir("vrun-dotenv");
    fs::create_dir_all(dir.join("config")).expect("create dir");
    fs::write(
        dir.join("config/app.env"),
        "# comment\nAPP_NAME=\"neotales\"\nAPP_ENV=prod\nFULL=\"$APP_NAME-$APP_ENV\"\nRAW='$APP_NAME'\n",
    )
    .expect("write env");

    let output = Runner::new()
        .current_dir(&dir)
        .output(
            r#"
            dotenv "config/app.env"
            printf '%s|%s|%s|%s' "$APP_NAME" "$APP_ENV" "$FULL" "$RAW"
            "#,
        )
        .expect("run");

    fs::remove_dir_all(&dir).expect("cleanup");

    assert!(output.is_ok());
    assert_eq!(output.text(), "neotales|prod|neotales-prod|$APP_NAME");
}

#[test]
fn pipes_and_short_circuit_chains_work() {
    if which("grep").is_none() || which("tr").is_none() {
        return;
    }

    let output = Runner::new()
        .output(
            r#"
            false || echo "recovered" | tr 'a-z' 'A-Z'
            true && echo "second"
            false && echo "skipped"
            echo "alpha" | grep -q "beta" || echo "not-found"
            "#,
        )
        .expect("run");

    assert!(output.is_ok());
    assert_eq!(output.lines(), ["RECOVERED", "second", "not-found"]);
}

#[test]
fn missing_command_reports_127_and_or_branch_runs() {
    let recovered = Runner::new()
        .templates(false)
        .output("missing-cmd-xyz || echo or-ok")
        .expect("|| chain runs after a missing program");

    assert!(recovered.is_ok());
    assert_eq!(recovered.code, 0);
    assert!(
        recovered.text().contains("or-ok"),
        "stdout was {:?}",
        recovered.text()
    );

    let missing = Runner::new()
        .templates(false)
        .output("missing-cmd-xyz")
        .expect("a missing program is not a script error");

    assert_eq!(missing.code, 127);
    assert!(
        missing.error_text().contains("missing-cmd-xyz"),
        "stderr was {:?}",
        missing.error_text()
    );

    if which("sh").is_some() {
        let pipeline = Runner::new()
            .templates(false)
            .output("missing-cmd-xyz | sh -c cat")
            .expect("a missing pipeline stage is not a script error");

        assert_eq!(pipeline.code, 127);
        assert!(
            pipeline.error_text().contains("missing-cmd-xyz"),
            "stderr was {:?}",
            pipeline.error_text()
        );
    }
}

#[test]
fn file_redirections_create_append_and_read_stdin() {
    if which("cat").is_none() {
        return;
    }

    let dir = unique_temp_dir("vrun-redirect");
    fs::create_dir_all(&dir).expect("create dir");

    let output = Runner::new()
        .current_dir(&dir)
        .output(
            r#"
            echo "first" > out.txt
            echo "second" > out.txt
            echo "third" >> out.txt
            cat < out.txt
            "#,
        )
        .expect("run");

    let on_disk = fs::read_to_string(dir.join("out.txt")).expect("read out.txt");
    fs::remove_dir_all(&dir).expect("cleanup");

    assert!(output.is_ok());
    assert_eq!(on_disk, "second\nthird\n");
    assert_eq!(output.lines(), ["second", "third"]);
}

#[test]
fn process_substitution_stdin_command_feeds_command_stdin() {
    if which("tr").is_none() {
        return;
    }

    let output = Runner::new()
        .output(
            r#"
            tr 'a-z' 'A-Z' < (echo "from subcommand" && echo "line two")
            "#,
        )
        .expect("run");

    assert!(output.is_ok());
    assert_eq!(output.lines(), ["FROM SUBCOMMAND", "LINE TWO"]);
}

#[test]
fn grouping_with_parens_isolates_env_and_supports_redirects_and_pipes() {
    if which("grep").is_none() {
        return;
    }

    let dir = unique_temp_dir("vrun-group");
    fs::create_dir_all(&dir).expect("create dir");

    let output = Runner::new()
        .current_dir(&dir)
        .output(
            r#"
            export OUTER="outer"
            (export OUTER="inner" && echo "$OUTER") > group.txt
            echo "after:$OUTER"
            (false || true) && echo "grouped-bool"
            (echo "keep-me" && echo "drop-me") | grep "keep"
            "#,
        )
        .expect("run");

    let group_file = fs::read_to_string(dir.join("group.txt")).expect("read group.txt");
    fs::remove_dir_all(&dir).expect("cleanup");

    assert!(output.is_ok());
    assert_eq!(group_file, "inner\n");
    assert_eq!(output.lines(), ["after:outer", "grouped-bool", "keep-me"]);
}

#[test]
fn gotmpl_renders_os_env_args_and_sprig_helpers() {
    let output = Runner::new()
        .env("GREETING", "world")
        .arg("cli-arg")
        .data("custom", Value::String("extra".to_owned()))
        .output(
            r#"
            {{- if eq .os.platform "windows" -}}
            echo "win:{{ .os.arch }}:{{ .env.GREETING | upper }}"
            {{- else -}}
            echo "platform={{ .os.platform }} arch={{ .os.arch }} msg={{ .env.GREETING | upper }} opt={{ .env.UNSET_VAR | default "none" }} custom={{ .custom }}"
            {{- end }}
            echo "arg1=$1"
            "#,
        )
        .expect("run");

    assert!(output.is_ok());
    let expected_first = if cfg!(windows) {
        format!("win:{}:WORLD", std::env::consts::ARCH)
    } else {
        format!(
            "platform={} arch={} msg=WORLD opt=none custom=extra",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    };
    assert_eq!(output.lines(), [expected_first, "arg1=cli-arg".to_owned()]);

    let logic = Runner::new()
        .env("A", "yes")
        .render(
            r#"{{ if and (ne .os.platform "plan9") (or (eq .env.A "yes") (not .env.B)) }}ok{{ end }}"#,
        )
        .expect("render");
    assert_eq!(logic, "ok");
}

#[test]
fn script_extension_defaults_to_vrun_and_can_be_overridden() {
    assert_eq!(DEFAULT_EXTENSION, ".vrun");

    let dir = unique_temp_dir("vrun-ext");
    fs::create_dir_all(&dir).expect("create dir");
    let vrun_file = dir.join("build.vrun");
    let custom_file = dir.join("build.task");
    fs::write(&vrun_file, "echo from-vrun\n").expect("write vrun");
    fs::write(&custom_file, "echo from-custom\n").expect("write custom");

    let default_runner = Runner::new();
    assert!(default_runner.is_script_file("build.vrun"));
    assert!(!default_runner.is_script_file("build.task"));
    assert!(!default_runner.is_script_file("echo hi\necho bye.vrun"));

    let out1 = default_runner
        .output_script(vrun_file.to_str().expect("utf8"))
        .expect("run vrun");
    assert_eq!(out1.text().trim(), "from-vrun");

    let custom_runner = Runner::new().extension("task");
    assert_eq!(custom_runner.get_extension(), ".task");
    assert!(custom_runner.is_script_file("build.task"));
    let out2 = custom_runner
        .output_script(custom_file.to_str().expect("utf8"))
        .expect("run custom");
    assert_eq!(out2.text().trim(), "from-custom");

    fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn global_exec_logger_observes_vrun_commands_until_detached() {
    let _guard = LOG_LOCK.lock().expect("lock");
    let count = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&count);

    let handle = add_logger(move |view: &CommandView| {
        if view.program == "echo" && view.args == ["vrun-logger-probe"] {
            counter.fetch_add(1, Ordering::SeqCst);
        }
    });

    Runner::new()
        .output("echo vrun-logger-probe")
        .expect("first run");
    assert_eq!(count.load(Ordering::SeqCst), 1);

    handle.detach();
    Runner::new()
        .output("echo vrun-logger-probe")
        .expect("second run");
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

static LOG_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn backslash_multiline_commands_and_windows_paths_work() {
    let out = Runner::new()
        .output(
            "printf '%s|%s|%s|%s\\n' \\\n  one \\\r\n  --flag \\\n  hel\\\nlo \\\n  C:\\Users\\test\\file.txt\n\
             echo \"multi \\\nline\"\n\
             echo first \\\n  && echo second",
        )
        .expect("multiline");

    assert!(out.is_ok());
    assert_eq!(
        out.lines(),
        [
            "one|--flag|hello|C:\\Users\\test\\file.txt",
            "multi line",
            "first",
            "second",
        ]
    );

    if which("grep").is_some() {
        let piped = Runner::new()
            .output("echo piped-line \\\n  | grep piped")
            .expect("multiline pipe");
        assert_eq!(piped.text().trim(), "piped-line");
    }
}

#[test]
fn neotales_args_line_populates_flags_and_positional_in_model() {
    let split = split_args("--release --target 'x86_64 linux' input.vrun");
    let parsed = parse_args(&split);
    assert_eq!(parsed.get_bool("release"), Some(true));
    assert_eq!(parsed.get_str("target"), Some("x86_64 linux"));
    assert_eq!(parsed.positional(), ["input.vrun"]);

    let output = Runner::new()
        .args_line("--release --target 'x86_64 linux' input.vrun")
        .output(
            r#"
            {{- if .flags.release -}}
            echo "target={{ .flags.target }} pos={{ index .positional 0 }} raw={{ index .args 0 }}"
            {{- end -}}
            "#,
        )
        .expect("run");

    assert!(output.is_ok());
    assert_eq!(
        output.text().trim(),
        "target=x86_64 linux pos=input.vrun raw=--release"
    );
}

#[test]
fn exit_code_env_var_is_updated_between_completed_lines() {
    if which("sh").is_none() {
        return;
    }

    let output = Runner::new()
        .output(
            r#"
            echo "initial:$EXIT_CODE"
            sh -c "exit 7"
            echo "after-fail:$EXIT_CODE"
            echo "after-ok:$EXIT_CODE"
            sh -c "exit 5" || echo "or:$EXIT_CODE"
            (sh -c "exit 9")
            echo "after-group:$EXIT_CODE"
            "#,
        )
        .expect("run");

    assert!(output.is_ok());
    assert_eq!(
        output.lines(),
        [
            "initial:0",
            "after-fail:7",
            "after-ok:0",
            "or:5",
            "after-group:9",
        ]
    );
    assert_eq!(output.env.get("EXIT_CODE").map(String::as_str), Some("0"));

    let fail_fast = Runner::new()
        .fail_fast(true)
        .output(
            r#"
            sh -c "exit 4"
            echo "should-not-run:$EXIT_CODE"
            "#,
        )
        .expect("fail_fast");
    assert_eq!(fail_fast.code, 4);
    assert_eq!(
        fail_fast.env.get("EXIT_CODE").map(String::as_str),
        Some("4")
    );
    assert_eq!(fail_fast.lines(), [] as [String; 0]);
}

#[test]
fn if_elseif_else_supports_comparisons_tests_and_commands() {
    let dir = unique_temp_dir("vrun-if");
    fs::create_dir_all(dir.join("sub")).expect("create dir");
    fs::write(dir.join("present.txt"), "ok\n").expect("write file");

    let output = Runner::new()
        .current_dir(&dir)
        .output(
            r#"
            export ENV="staging"
            if $ENV == "prod" {
                echo "prod"
            } elseif $ENV == "staging" && -f "present.txt" {
                export CHOSEN="yes"
                echo "staging-file"
            } else {
                echo "other"
            }

            if false {
                echo "no"
            } elif -d "sub" {
                echo "dir-ok"
            }

            if -z "" && ! -e "missing.txt" {
                echo "empty-and-missing"
            } else if true {
                echo "unreachable"
            }

            export COUNT="10"
            if $COUNT > 2 && $COUNT <= 10 {
                echo "numeric-ok:$CHOSEN"
            }

            sh -c "exit 3"
            if $EXIT_CODE != 0 {
                echo "caught:$EXIT_CODE"
            }
            "#,
        )
        .expect("run");

    fs::remove_dir_all(&dir).expect("cleanup");

    assert!(output.is_ok());
    assert_eq!(
        output.lines(),
        [
            "staging-file",
            "dir-ok",
            "empty-and-missing",
            "numeric-ok:yes",
            "caught:3",
        ]
    );
    assert_eq!(output.env.get("CHOSEN").map(String::as_str), Some("yes"));
}

#[test]
fn if_supports_command_conditions_allman_braces_and_brace_words() {
    if which("grep").is_none() || which("sh").is_none() {
        return;
    }

    let output = Runner::new()
        .env("ITEM", "alpha")
        .output(
            r#"
            if echo "hello world" | grep -q "world"
            {
                echo "cmd-cond-ok"
            }
            else
            {
                echo "cmd-cond-fail"
            }

            if ! sh -c "exit 2" {
                echo "negated-cmd-ok"
            }

            echo "${UNSET:-fallback}" {} "{a,b}"
            "#,
        )
        .expect("run");

    assert!(output.is_ok());
    assert_eq!(
        output.lines(),
        ["cmd-cond-ok", "negated-cmd-ok", "fallback {} {a,b}"]
    );
}

#[test]
fn exit_builtin_stops_execution_with_code_and_respects_subshells() {
    if which("sh").is_none() {
        return;
    }

    // Explicit exit inside nested if stops remaining lines and && chains.
    let explicit = Runner::new()
        .output(
            r#"
            echo "before"
            if true {
                if true {
                    exit 42 && echo "never-and"
                }
                echo "never-outer-if"
            }
            echo "never-after"
            "#,
        )
        .expect("run explicit exit");
    assert_eq!(explicit.code, 42);
    assert_eq!(
        explicit.env.get("EXIT_CODE").map(String::as_str),
        Some("42")
    );
    assert_eq!(explicit.lines(), ["before"]);

    // Bare `exit` uses the previous EXIT_CODE.
    let bare = Runner::new()
        .output(
            r#"
            sh -c "exit 9"
            exit
            echo "skipped"
            "#,
        )
        .expect("run bare exit");
    assert_eq!(bare.code, 9);
    assert_eq!(bare.env.get("EXIT_CODE").map(String::as_str), Some("9"));
    assert_eq!(bare.lines(), [] as [String; 0]);

    // `exit` inside `( ... )` exits only the subshell and sets EXIT_CODE for the parent.
    let subshell = Runner::new()
        .output(
            r#"
            (echo "in-sub" && exit 6 && echo "never")
            echo "parent:$EXIT_CODE"
            "#,
        )
        .expect("run subshell exit");
    assert!(subshell.is_ok());
    assert_eq!(subshell.lines(), ["in-sub", "parent:6"]);
}

#[test]
fn command_substitution_and_bare_or_prefix_assignments_work() {
    if which("tr").is_none() || which("sh").is_none() {
        return;
    }

    let output = Runner::new()
        .output(
            r#"
            MY_VAR="$(echo "whatever")"
            export UPPER=$(echo "hello" | tr 'a-z' 'A-Z')
            NESTED="$(echo "outer $(echo "inner")")"
            LITERAL='$(echo nope)'
            ESCAPED="\$(echo nope)"
            if "$(echo ok)" == "ok" {
                echo "cond-ok"
            }
            LOCAL_ONLY="temp" sh -c 'printf "%s\n" "$LOCAL_ONLY"'
            echo "after:$MY_VAR|$UPPER|$NESTED|$LITERAL|$ESCAPED|${LOCAL_ONLY:-unset}"
            "#,
        )
        .expect("run");

    assert!(output.is_ok());
    assert_eq!(
        output.lines(),
        [
            "cond-ok",
            "temp",
            "after:whatever|HELLO|outer inner|$(echo nope)|$(echo nope)|unset",
        ]
    );
    assert_eq!(
        output.env.get("MY_VAR").map(String::as_str),
        Some("whatever")
    );
    assert_eq!(output.env.get("UPPER").map(String::as_str), Some("HELLO"));
    assert_eq!(output.env.get("LOCAL_ONLY"), None);

    let failed_subst = Runner::new()
        .output(
            r#"
            RES="$(echo "partial" && sh -c "exit 5")"
            echo "res=$RES code=$EXIT_CODE"
            "#,
        )
        .expect("run failed subst");
    assert!(failed_subst.is_ok());
    assert_eq!(failed_subst.text().trim(), "res=partial code=5");

    let err = Script::parse("MY_VAR=\"$(echo hi\"").expect_err("unterminated command subst");
    assert!(matches!(err, Error::Parse { .. }));
}

#[test]
fn deeply_nested_scripts_and_conditions_are_rejected() {
    let deep_groups = format!("{}true{}", "(".repeat(100), ")".repeat(100));
    assert!(matches!(
        Script::parse(&deep_groups),
        Err(Error::Parse { .. })
    ));

    let deep_subst = format!("echo {}ok{}", "$(".repeat(100), ")".repeat(100));
    assert!(matches!(
        Script::parse(&deep_subst),
        Err(Error::Parse { .. })
    ));

    let deep_ifs = format!("{}echo ok{}", "if true { ".repeat(100), " }".repeat(100));
    assert!(matches!(Script::parse(&deep_ifs), Err(Error::Parse { .. })));

    let deep_nots = format!("if {}true {{ echo ok }}", "! ".repeat(100));
    assert!(matches!(
        Script::parse(&deep_nots),
        Err(Error::Parse { .. })
    ));

    let long_chain = format!("if true{} {{ echo ok }}", " && true".repeat(100));
    assert!(matches!(
        Script::parse(&long_chain),
        Err(Error::Parse { .. })
    ));
}

#[test]
fn debug_output_redacts_environment_secrets() {
    let secret = "SUPER_SECRET_TOKEN_VALUE_12345";
    let runner = Runner::new().env_clear().env("API_TOKEN", secret);
    let runner_dbg = format!("{runner:?}");
    assert!(!runner_dbg.contains(secret));
    assert!(runner_dbg.contains("env_count"));

    let out = runner.output("echo hello").expect("run");
    let out_dbg = format!("{out:?}");
    assert!(!out_dbg.contains(secret));
    assert!(out_dbg.contains("env_count"));
    assert_eq!(out.env.get("API_TOKEN").map(String::as_str), Some(secret));
}

#[test]
fn command_name_substitution_executes_only_once() {
    if which("sh").is_none() || which("cat").is_none() {
        return;
    }

    let dir = unique_temp_dir("vrun-subst-once");
    fs::create_dir_all(&dir).expect("create dir");
    let count_file = dir.join("count.txt");

    let out = Runner::new()
        .current_dir(&dir)
        .output(
            r#"
            "$(sh -c 'printf x >> count.txt; printf echo')" single
            "$(sh -c 'printf x >> count.txt; printf echo')" piped | cat
            "#,
        )
        .expect("run");

    let ticks = fs::read_to_string(&count_file).expect("read count");
    fs::remove_dir_all(&dir).expect("cleanup");

    assert!(out.is_ok());
    assert_eq!(out.lines(), ["single", "piped"]);
    assert_eq!(ticks, "xx");
}

#[test]
fn pipeline_explicit_stdout_redirect_writes_to_file_not_downstream() {
    if which("cat").is_none() {
        return;
    }

    let dir = unique_temp_dir("vrun-pipe-redir");
    fs::create_dir_all(&dir).expect("create dir");

    let out = Runner::new()
        .current_dir(&dir)
        .output("echo secret > leaked.txt | cat")
        .expect("run");

    let file_text = fs::read_to_string(dir.join("leaked.txt")).expect("read file");
    fs::remove_dir_all(&dir).expect("cleanup");

    assert!(out.is_ok());
    assert_eq!(file_text, "secret\n");
    assert_eq!(out.stdout, [] as [u8; 0]);
}

#[test]
fn repeated_block_redirects_write_only_to_final_target() {
    let dir = unique_temp_dir("vrun-multi-redir");
    fs::create_dir_all(&dir).expect("create dir");

    let out = Runner::new()
        .current_dir(&dir)
        .output("(echo hi) > first.txt > second.txt")
        .expect("run");

    let first = fs::read_to_string(dir.join("first.txt")).expect("read first");
    let second = fs::read_to_string(dir.join("second.txt")).expect("read second");
    fs::remove_dir_all(&dir).expect("cleanup");

    assert!(out.is_ok());
    assert_eq!(first, "");
    assert_eq!(second, "hi\n");
}

#[test]
fn max_output_bytes_bounds_script_capture() {
    if which("sh").is_none() {
        return;
    }

    let out = Runner::new()
        .max_output_bytes(32)
        .output(
            r#"
            sh -c 'i=0; while [ "$i" -lt 2048 ]; do printf 0123456789abcdef; i=$((i + 1)); done'
            echo trailing
            "#,
        )
        .expect("run");

    assert!(out.is_ok());
    assert_eq!(out.stdout.len(), 32);
}

#[test]
fn large_integer_comparison_preserves_precision() {
    let out = Runner::new()
        .output(
            r#"
            if 9007199254740993 == 9007199254740992 {
                echo "equal-bug"
            } else {
                echo "distinct-ok"
            }
            "#,
        )
        .expect("run");

    assert!(out.is_ok());
    assert_eq!(out.lines(), ["distinct-ok"]);
}

#[test]
fn cd_pwd_and_cwd_builtins_support_relative_parent_dash_and_redirections() {
    let root = unique_temp_dir("vrun-cd-pwd");
    let sub_a = root.join("alpha");
    let sub_b = root.join("beta");
    let home = root.join("home");
    fs::create_dir_all(&sub_a).expect("create alpha");
    fs::create_dir_all(&sub_b).expect("create beta");
    fs::create_dir_all(&home).expect("create home");

    let canon_root = root.canonicalize().expect("canon root");
    let canon_a = sub_a.canonicalize().expect("canon a");
    let canon_b = sub_b.canonicalize().expect("canon b");
    let canon_home = home.canonicalize().expect("canon home");

    let out = Runner::new()
        .current_dir(&canon_a)
        .env("HOME", home.to_string_lossy().as_ref())
        .output(
            r#"
            pwd
            cwd
            cd "../beta"
            CUR_A="$(pwd)"
            CUR_B="$(cwd)"
            echo "$CUR_A|$CUR_B|$PWD|$OLDPWD"
            cd -
            echo "back:$(pwd)"
            (cd ".." && echo "subshell:$(pwd)")
            echo "after-sub:$(pwd)"
            cd
            echo "home:$(pwd)"
            cwd > cwd_out.txt
            "#,
        )
        .expect("run");

    let redirected = fs::read_to_string(canon_home.join("cwd_out.txt")).expect("read cwd_out.txt");
    let has_tr = which("tr").is_some();
    let piped = if has_tr {
        Some(
            Runner::new()
                .current_dir(&canon_root)
                .output("pwd | tr 'a-z' 'A-Z'")
                .expect("run piped pwd"),
        )
    } else {
        None
    };

    let missing_err = Runner::new()
        .current_dir(&canon_root)
        .output("cd \"./does-not-exist\"")
        .expect_err("missing cd target should error");
    let extra_arg_err = Runner::new()
        .current_dir(&canon_root)
        .output("pwd extra")
        .expect_err("pwd with extra arg should error");

    fs::remove_dir_all(&root).expect("cleanup");

    assert!(out.is_ok());
    assert_eq!(
        out.lines(),
        [
            canon_a.to_string_lossy().as_ref(),
            canon_a.to_string_lossy().as_ref(),
            &format!(
                "{}|{}|{}|{}",
                canon_b.display(),
                canon_b.display(),
                canon_b.display(),
                canon_a.display()
            ),
            &canon_a.to_string_lossy(),
            &format!("back:{}", canon_a.display()),
            &format!("subshell:{}", canon_root.display()),
            &format!("after-sub:{}", canon_a.display()),
            &format!("home:{}", canon_home.display()),
        ]
    );
    assert_eq!(redirected.trim(), canon_home.to_string_lossy().as_ref());

    if let Some(piped_out) = piped {
        assert!(piped_out.is_ok());
        assert_eq!(
            piped_out.text().trim(),
            canon_root.to_string_lossy().to_ascii_uppercase()
        );
    }

    assert!(matches!(missing_err, Error::Io { .. }));
    assert!(matches!(extra_arg_err, Error::Builtin { name, .. } if name == "pwd"));
}

#[test]
fn pushd_and_popd_manage_directory_stack_and_subshells() {
    let root = unique_temp_dir("vrun-pushd-popd");
    let one = root.join("one");
    let two = one.join("two");
    let sibling = root.join("sibling");
    fs::create_dir_all(&two).expect("create two");
    fs::create_dir_all(&sibling).expect("create sibling");

    let canon_root = root.canonicalize().expect("canon root");
    let canon_one = one.canonicalize().expect("canon one");
    let canon_two = two.canonicalize().expect("canon two");
    let canon_sibling = sibling.canonicalize().expect("canon sibling");

    let out = Runner::new()
        .current_dir(&canon_root)
        .output(
            r#"
            pushd "one"
            pushd "two"
            pushd "../../sibling"
            pushd
            (pushd ".." && echo "sub:$(pwd)")
            echo "parent-cwd:$(cwd)"
            if true {
                pushd "../../sibling"
            } > block.txt
            popd
            popd
            popd
            popd
            echo "final:$(pwd)"
            "#,
        )
        .expect("run");

    let block_text = fs::read_to_string(canon_two.join("block.txt")).expect("read block.txt");

    let empty_popd = Runner::new()
        .current_dir(&canon_root)
        .output("popd")
        .expect_err("empty popd should fail");
    let empty_pushd = Runner::new()
        .current_dir(&canon_root)
        .output("pushd")
        .expect_err("empty 0-arg pushd should fail");

    fs::remove_dir_all(&root).expect("cleanup");

    assert!(out.is_ok());
    let root_s = canon_root.to_string_lossy();
    let one_s = canon_one.to_string_lossy();
    let two_s = canon_two.to_string_lossy();
    let sib_s = canon_sibling.to_string_lossy();
    assert_eq!(
        out.lines(),
        [
            format!("{one_s} {root_s}"),
            format!("{two_s} {one_s} {root_s}"),
            format!("{sib_s} {two_s} {one_s} {root_s}"),
            format!("{two_s} {sib_s} {one_s} {root_s}"),
            format!("{one_s} {two_s} {sib_s} {one_s} {root_s}"),
            format!("sub:{one_s}"),
            format!("parent-cwd:{two_s}"),
            // inside `if true { pushd "../sibling" }`: stack becomes [sib, two, sib, one, root]
            format!("{two_s} {sib_s} {one_s} {root_s}"),
            format!("{sib_s} {one_s} {root_s}"),
            format!("{one_s} {root_s}"),
            root_s.to_string(),
            format!("final:{root_s}"),
        ]
    );
    assert_eq!(
        block_text.trim(),
        format!("{sib_s} {two_s} {sib_s} {one_s} {root_s}")
    );
    assert!(matches!(empty_popd, Error::Builtin { name, .. } if name == "popd"));
    assert!(matches!(empty_pushd, Error::Builtin { name, .. } if name == "pushd"));
}

#[test]
fn fallback_builtins_work_when_path_is_empty() {
    use std::os::unix::fs::PermissionsExt;

    let dir = unique_temp_dir("vrun-fallbacks");
    let bin1 = dir.join("bin1");
    let bin2 = dir.join("bin2");
    fs::create_dir_all(&bin1).expect("create bin1");
    fs::create_dir_all(&bin2).expect("create bin2");

    let custom_tool_1 = bin1.join("my-tool");
    let custom_tool_2 = bin2.join("my-tool");
    fs::write(&custom_tool_1, "#!/bin/sh\nexit 0\n").expect("write tool1");
    fs::write(&custom_tool_2, "#!/bin/sh\nexit 0\n").expect("write tool2");
    fs::set_permissions(&custom_tool_1, fs::Permissions::from_mode(0o755)).expect("chmod1");
    fs::set_permissions(&custom_tool_2, fs::Permissions::from_mode(0o755)).expect("chmod2");

    let out = Runner::new()
        .current_dir(&dir)
        .env("PATH", "")
        .output(
            r#"
            echo "plain"
            echo -n "no-nl|"
            echo -e "esc\tok"
            print "printed"
            print -n "p-no-nl|"
            printf '%s=%04d\n' item 7
            printf '[%s]' a b
            echo ""
            echo "from-file" > data.txt
            cat data.txt
            cat -n < data.txt
            cat < (echo "sub-in")
            echo "piped-cat" | cat
            X="$(printf '%s' sub)"
            echo "subst:$X"
            which echo && echo "unexpected-which"
            echo "which-empty:$EXIT_CODE"
            which -s echo || echo "which-silent-miss"
            cat "missing-file.txt" || echo "cat-miss:$EXIT_CODE"
            "#,
        )
        .expect("run fallbacks");

    assert!(out.is_ok(), "stderr: {}", out.error_text());
    assert_eq!(
        out.lines(),
        [
            "plain",
            "no-nl|esc\tok",
            "printed",
            "p-no-nl|item=0007",
            "[a][b]",
            "from-file",
            "     1\tfrom-file",
            "sub-in",
            "piped-cat",
            "subst:sub",
            "which-empty:1",
            "which-silent-miss",
            "cat-miss:1",
        ]
    );
    assert!(out.error_text().contains("missing-file.txt"));

    let path_val = format!("{}:{}", bin1.display(), bin2.display());
    let which_out = Runner::new()
        .current_dir(&dir)
        .env("PATH", &path_val)
        .output(
            r#"
            which my-tool
            which -a my-tool
            which -s my-tool && echo "silent-ok"
            "#,
        )
        .expect("run which");

    fs::remove_dir_all(&dir).expect("cleanup");

    assert!(which_out.is_ok());
    assert_eq!(
        which_out.lines(),
        [
            custom_tool_1.to_string_lossy().as_ref(),
            custom_tool_1.to_string_lossy().as_ref(),
            custom_tool_2.to_string_lossy().as_ref(),
            "silent-ok",
        ]
    );
}

#[test]
fn which_miss_names_the_program_unless_silent() {
    let dir = unique_temp_dir("vrun-which-miss");
    fs::create_dir_all(&dir).expect("create dir");

    let miss = Runner::new()
        .current_dir(&dir)
        .env("PATH", "")
        .output("which missing-which-name")
        .expect("run which miss");

    let silent = Runner::new()
        .current_dir(&dir)
        .env("PATH", "")
        .output("which -s missing-which-name")
        .expect("run which silent miss");

    fs::remove_dir_all(&dir).expect("cleanup");

    assert_eq!(miss.code, 1);
    assert_eq!(miss.stdout, [] as [u8; 0]);
    assert!(
        miss.error_text()
            .contains("which: no missing-which-name in ("),
        "stderr: {}",
        miss.error_text()
    );

    assert_eq!(silent.code, 1);
    assert_eq!(silent.stderr, [] as [u8; 0]);
}

#[test]
fn true_false_and_mkdir_builtins_work_when_path_is_empty() {
    let dir = unique_temp_dir("vrun-true-false-mkdir");
    fs::create_dir_all(&dir).expect("create dir");

    let out = Runner::new()
        .current_dir(&dir)
        .env("PATH", "")
        .output(
            r#"
            false || echo "or-ok"
            true && echo "yes"
            false ignored arguments || echo "false-args:$EXIT_CODE"
            true ignored && echo "true-args"
            mkdir missing/b || echo "no-parent:$EXIT_CODE"
            mkdir -m 755 nope || echo "bad-flag:$EXIT_CODE"
            mkdir -z also-nope || echo "bad-short-flag:$EXIT_CODE"
            mkdir -p a/b
            mkdir -p a/b && echo "second-ok"
            mkdir -p m1 m2 && echo "multi-ok"
            "#,
        )
        .expect("run builtins");

    let created = dir.join("a/b").is_dir();
    let missing_left = dir.join("missing").exists();
    let nope_left = dir.join("nope").exists();
    let also_nope_left = dir.join("also-nope").exists();
    let multi = dir.join("m1").is_dir() && dir.join("m2").is_dir();

    fs::remove_dir_all(&dir).expect("cleanup");

    assert!(out.is_ok(), "stderr: {}", out.error_text());
    assert_eq!(
        out.lines(),
        [
            "or-ok",
            "yes",
            "false-args:1",
            "true-args",
            "no-parent:1",
            "bad-flag:1",
            "bad-short-flag:1",
            "second-ok",
            "multi-ok",
        ]
    );
    assert!(created, "mkdir -p a/b should create a/b");
    assert!(!missing_left, "mkdir missing/b must not create missing");
    assert!(!nope_left, "mkdir -m must not create the target");
    assert!(!also_nope_left, "mkdir -z must not create the target");
    assert!(multi, "mkdir -p m1 m2 should create both");
    assert!(out.error_text().contains("invalid option"));
}

#[test]
fn try_catch_handles_bad_exit_codes_with_empty_path() {
    let out = Runner::new()
        .env("PATH", "")
        .output(
            r#"
            try {
                false
                echo "skipped"
            } catch {
                echo "caught"
            }
            try {
                false || echo "ok"
            } catch {
                echo "no"
            }
            try {
                missing-cmd-xyz
            } catch {
                echo "code:$EXIT_CODE"
            }
            try {
                true
            } catch {
                echo "no"
            }
            "#,
        )
        .expect("run try");

    assert!(out.is_ok(), "stderr: {}", out.error_text());
    assert_eq!(out.lines(), ["caught", "ok", "code:127"]);

    let err = Script::parse("try { } catch { echo hi }").expect_err("empty try is a parse error");
    assert!(matches!(err, Error::Parse { .. }));
    let err = Script::parse("try { true } catch { }").expect_err("empty catch is a parse error");
    assert!(matches!(err, Error::Parse { .. }));
}

#[test]
fn try_catch_numbered_arms_select_by_exit_code() {
    let out = Runner::new()
        .env("PATH", "")
        .output(
            r#"
            try {
                missing-cmd-xyz
            } catch 127 {
                echo "missing"
            } catch {
                echo "other"
            }
            try {
                missing-cmd-xyz
            } catch 126 {
                echo "no"
            }
            try {
                missing-cmd-xyz
            } catch 126 {
                echo "no"
            } catch {
                echo "other"
            }
            "#,
        )
        .expect("run numbered try");

    assert_eq!(out.code, 0, "stderr: {}", out.error_text());
    assert_eq!(out.lines(), ["missing", "other"]);

    let out = Runner::new()
        .env("PATH", "")
        .output(
            r#"
            try {
                missing-cmd-xyz
            } catch 126 {
                echo "no"
            }
            "#,
        )
        .expect("run unmatched numbered try");

    assert_eq!(out.code, 127);
    assert!(out.lines().is_empty(), "stdout: {}", out.text());

    for source in [
        "try { true } catch 126 { echo a } catch { echo b } catch 1 { echo c }",
        "try { true } catch 127 { echo a } catch 127 { echo b }",
        "try { true } catch 0 { echo a }",
        "try { true } catch nope { echo a }",
    ] {
        let err = Script::parse(source).expect_err("invalid catch configuration");
        assert!(matches!(err, Error::Parse { .. }), "source: {source}");
    }
}

#[test]
fn semicolons_separate_statements_on_one_line() {
    let out = Runner::new()
        .env("PATH", "")
        .output("echo a; echo b; echo http://example.com; echo a,b;")
        .expect("run semicolons");

    assert!(out.is_ok(), "stderr: {}", out.error_text());
    assert_eq!(out.lines(), ["a", "b", "http://example.com", "a,b"]);
}

#[test]
fn switch_case_break_fallthrough_and_default_work_with_empty_path() {
    let out = Runner::new()
        .env("PATH", "")
        .output(
            r#"
            switch ("a") { case "a": echo hit; break; case "b": echo no; default: echo def }
            KIND="a"
            switch ($KIND) {
            case "a":
                echo hit-var
                break
            case "b":
                echo no
            default:
                echo def
            }
            switch ("match4") {
            case "match4", "match5":
                echo multi-four
            }
            switch ("match5") {
            case "match4", "match5":
                echo multi-five
            }
            switch ("m") {
            case "m" :
                echo spaced-colon
            }
            switch ("x") {
            case "x":
                echo before-fall
                fallthrough:
            case "y":
                echo after-fall
            }
            switch ("x") {
            case "x":
                echo before-fall-semi
                fallthrough;
            case "y":
                echo after-fall-semi
            }
            switch ("zzz") {
            case "nope":
                echo no
            default:
                echo only-default
            }
            switch ("zzz") {
            case "nope":
                echo no
            }
            echo "end:$EXIT_CODE"
            "#,
        )
        .expect("run switch");

    assert!(out.is_ok(), "stderr: {}", out.error_text());
    assert_eq!(
        out.lines(),
        [
            "hit",
            "hit-var",
            "multi-four",
            "multi-five",
            "spaced-colon",
            "before-fall",
            "after-fall",
            "before-fall-semi",
            "after-fall-semi",
            "only-default",
            "end:0",
        ]
    );
}

#[test]
fn switch_break_and_return_control_flow_with_empty_path() {
    let out = Runner::new()
        .env("PATH", "")
        .output(
            r#"
            switch ("outer") {
            case "outer":
                echo "outer-before"
                switch ("inner") {
                case "inner":
                    echo "inner"
                    break
                }
                echo "outer-after"
                break
            }
            echo "done"

            switch ("a") {
            case "a":
                echo "before-return"
                return
            default:
                echo "no"
            }
            echo "skipped"
            "#,
        )
        .expect("run control flow");

    assert_eq!(out.code, 0, "stderr: {}", out.error_text());
    assert_eq!(
        out.lines(),
        [
            "outer-before",
            "inner",
            "outer-after",
            "done",
            "before-return"
        ]
    );

    let nested_break = Runner::new()
        .env("PATH", "")
        .output(
            r#"
            switch ("o") {
            case "o":
                if true {
                    echo "in-if"
                    break
                }
                echo "after-if"
                try {
                    echo "in-try"
                    break
                } catch {
                    echo "caught"
                }
                echo "after-try"
                break
            }
            echo "after-switch"
            "#,
        )
        .expect("run nested break");

    assert_eq!(
        nested_break.code,
        0,
        "stderr: {}",
        nested_break.error_text()
    );
    assert_eq!(
        nested_break.lines(),
        ["in-if", "after-switch"],
        "stderr: {}",
        nested_break.error_text()
    );

    let code_two = Runner::new()
        .env("PATH", "")
        .output("return 2\necho skipped")
        .expect("run return 2");

    assert_eq!(code_two.code, 2);
    assert!(code_two.lines().is_empty(), "stdout: {}", code_two.text());
}

#[test]
fn switch_syntax_errors_are_rejected() {
    for source in [
        "switch (x) { }",
        "break",
        "(break)",
        "switch (x) { case \"a\": break } break",
        "switch (x) { case \"a\": fallthrough }",
        "switch (x) { case \"a\": echo a; fallthrough; echo b }",
        "switch (x) { default: echo a; default: echo b }",
        "switch (x) { default: echo a; case \"b\": echo b }",
        "switch x { case \"a\": echo a }",
        "switch (x { case \"a\": echo a }",
        "switch (x) { case \"a\" echo a }",
        "switch (x) { case : echo a }",
    ] {
        let err = Script::parse(source).expect_err("invalid switch");
        assert!(matches!(err, Error::Parse { .. }), "source: {source}");
    }
}

#[test]
fn external_executables_take_precedence_over_fallback_builtins() {
    use std::os::unix::fs::PermissionsExt;

    if which("sh").is_none() {
        return;
    }

    let dir = unique_temp_dir("vrun-ext-override");
    fs::create_dir_all(&dir).expect("create dir");
    let custom_echo = dir.join("echo");
    fs::write(&custom_echo, "#!/bin/sh\nprintf 'CUSTOM:%s\\n' \"$*\"\n").expect("write echo");
    fs::set_permissions(&custom_echo, fs::Permissions::from_mode(0o755)).expect("chmod echo");

    let out = Runner::new()
        .env("PATH", dir.to_string_lossy().as_ref())
        .output("echo hello world")
        .expect("run overridden echo");

    fs::remove_dir_all(&dir).expect("cleanup");

    assert!(out.is_ok());
    assert_eq!(out.lines(), ["CUSTOM:hello world"]);
}
