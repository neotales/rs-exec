//! Behaviour tests that run a real process on the machine.

#![cfg(unix)]

use std::ffi::OsStr;
use std::fs;
use std::io::Read as _;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use std::time::{Duration, Instant};

use neotales_exec::{
    Command, CommandView, Error, Output, OutputLimitPolicy, OutputStream, WhichOptions, add_logger,
    which, which_all, which_first,
};

fn text(output: &Output) -> String {
    output.text().trim().to_owned()
}

fn unique_temp_dir(prefix: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "{prefix}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos())
    ))
}

#[test]
fn echo_output_is_captured() {
    let output = Command::new("echo").arg("hello").output().expect("echo");

    assert_eq!(output.code, 0);
    assert!(output.is_ok());
    assert_eq!(text(&output), "hello");
    assert_eq!(output.stages.len(), 1);
    assert_eq!(output.program, "echo");
}

#[test]
fn parse_keeps_a_quoted_argument() {
    let command = Command::parse("echo 'hello world'").expect("parse");

    assert_eq!(command.get_program(), "echo");
    let args: Vec<&OsStr> = command.get_args().collect();
    assert_eq!(args, [OsStr::new("hello world")]);

    let output = command.output().expect("echo");
    assert_eq!(text(&output), "hello world");
}

#[test]
fn parse_of_empty_text_is_an_error() {
    assert!(Command::parse("").is_err());
    assert!(Command::new("").output().is_err());
}

#[test]
fn inspection_and_env_methods_mirror_std_process_command() {
    let command = Command::new("sh")
        .arg("-c")
        .args(["echo hi"])
        .env("ALPHA", "1")
        .envs([("BETA", "2"), ("ALPHA", "override")])
        .env_remove("GAMMA")
        .current_dir("/tmp");

    assert_eq!(command.get_program(), OsStr::new("sh"));
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        [OsStr::new("-c"), OsStr::new("echo hi")]
    );
    assert_eq!(command.get_env("ALPHA"), Some(OsStr::new("override")));
    assert_eq!(command.get_env("BETA"), Some(OsStr::new("2")));
    assert_eq!(command.get_env("GAMMA"), None);
    assert_eq!(command.get_env("MISSING"), None);
    assert_eq!(command.get_current_dir(), Some(Path::new("/tmp")));

    let envs: Vec<(&OsStr, Option<&OsStr>)> = command.get_envs().collect();
    assert_eq!(
        envs,
        [
            (OsStr::new("ALPHA"), Some(OsStr::new("override"))),
            (OsStr::new("BETA"), Some(OsStr::new("2"))),
            (OsStr::new("GAMMA"), None),
        ]
    );

    let cleared = command.env_clear().env("ONLY", "yes");
    assert_eq!(cleared.get_env("BETA"), None);
    assert_eq!(cleared.get_env("ONLY"), Some(OsStr::new("yes")));
}

#[test]
fn env_clear_and_env_remove_affect_child_process() {
    if which("sh").is_none() {
        return;
    }

    let output = Command::new("/bin/sh")
        .env_clear()
        .env("KEEP_ME", "value")
        .args(["-c", "printf '%s|%s' \"$KEEP_ME\" \"${HOME:-none}\""])
        .output()
        .expect("sh");

    assert_eq!(output.text(), "value|none");

    let output = Command::new("sh")
        .env("TO_REMOVE", "gone")
        .env_remove("TO_REMOVE")
        .args(["-c", "printf '%s' \"${TO_REMOVE:-removed}\""])
        .output()
        .expect("sh");

    assert_eq!(output.text(), "removed");
}

#[test]
fn exec_respects_user_stdio_without_overriding_defaults() {
    if which("sh").is_none() || which("cat").is_none() {
        return;
    }

    let dir = unique_temp_dir("neotales-exec-stdio");
    fs::create_dir_all(&dir).expect("create temp dir");
    let in_path = dir.join("in.txt");
    let out_path = dir.join("out.txt");
    fs::write(&in_path, "from-stdin").expect("write input");

    let in_file = fs::File::open(&in_path).expect("open input");
    let out_file = fs::File::create(&out_path).expect("create output");

    // Redirect stdout to a file and read stdin from a file via exec().
    let result = Command::new("cat")
        .stdin(in_file)
        .stdout(out_file)
        .exec()
        .expect("cat exec");
    assert!(result.is_ok());
    assert_eq!(result.stdout, [] as [u8; 0]);
    assert_eq!(
        fs::read_to_string(&out_path).expect("read out"),
        "from-stdin"
    );

    // Explicitly passing Stdio::piped() to exec() still captures stdout into Output.
    let piped = Command::new("echo")
        .arg("piped-via-exec")
        .stdout(Stdio::piped())
        .exec()
        .expect("echo exec");
    assert_eq!(text(&piped), "piped-via-exec");

    fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn run_enforces_inherited_stdout_and_stderr() {
    if which("sh").is_none() {
        return;
    }

    let dir = unique_temp_dir("neotales-exec-run-inherit");
    fs::create_dir_all(&dir).expect("create temp dir");
    let in_path = dir.join("in.txt");
    let out_path = dir.join("out.txt");
    let err_path = dir.join("err.txt");
    fs::write(&in_path, "stdin-data").expect("write input");

    let in_file = fs::File::open(&in_path).expect("open input");
    let out_file = fs::File::create(&out_path).expect("create output");
    let err_file = fs::File::create(&err_path).expect("create stderr");

    // File redirections on stdout/stderr must be overridden to inherited by run(), while stdin is
    // still honoured.
    let result = Command::new("sh")
        .args([
            "-c",
            "read line; printf '%s\\n' \"$line\"; printf 'err\\n' >&2",
        ])
        .stdin(in_file)
        .stdout(out_file)
        .stderr(err_file)
        .run()
        .expect("sh run");
    assert!(result.is_ok());
    assert_eq!(result.stdout, [] as [u8; 0]);
    assert_eq!(result.stderr, [] as [u8; 0]);
    assert_eq!(fs::read_to_string(&out_path).expect("read out"), "");
    assert_eq!(fs::read_to_string(&err_path).expect("read err"), "");

    // Stdio::piped() on stdout/stderr must also be overridden to inherited by run().
    let piped_override = Command::new("sh")
        .args(["-c", "printf 'out'; printf 'err' >&2"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .run()
        .expect("sh run piped override");
    assert!(piped_override.is_ok());
    assert_eq!(piped_override.stdout, [] as [u8; 0]);
    assert_eq!(piped_override.stderr, [] as [u8; 0]);

    fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn spawn_and_status_behave_like_std_process_command() {
    let mut child = Command::new("echo")
        .arg("spawned")
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn");

    let mut buf = String::new();
    child
        .stdout
        .take()
        .expect("stdout")
        .read_to_string(&mut buf)
        .expect("read");
    let status = child.wait().expect("wait");
    assert!(status.success());
    assert_eq!(buf.trim(), "spawned");

    let status = Command::new("echo")
        .arg("status-ok")
        .stdout(Stdio::null())
        .status()
        .expect("status");
    assert!(status.success());
}

#[test]
fn two_stage_pipeline_keeps_the_last_output() {
    if which("grep").is_none() {
        return;
    }

    let output = Command::new("echo")
        .arg("Hello World")
        .pipe(Command::new("grep").arg("Hello"))
        .output()
        .expect("pipeline");

    assert_eq!(output.stages.len(), 2);
    assert_eq!(output.code, 0);
    assert_eq!(output.text(), "Hello World\n");
    assert_eq!(output.stages[0].code, 0);
    assert_eq!(output.stages[0].stdout, [] as [u8; 0]);
}

#[test]
fn three_stage_pipeline_does_not_deadlock() {
    if which("tr").is_none() || which("cat").is_none() {
        return;
    }

    let output = Command::new("echo")
        .arg("hello")
        .pipe(Command::new("tr").args(["a-z", "A-Z"]))
        .pipe(Command::new("cat"))
        .output()
        .expect("pipeline");

    assert_eq!(output.stages.len(), 3);
    assert_eq!(output.text(), "HELLO\n");
}

#[test]
fn a_signalled_earlier_stage_does_not_fail_the_last_stage() {
    if which("sh").is_none() {
        return;
    }

    // The first stage kills itself with SIGPIPE, which is what a writer sees when the reader has
    // gone; the reader still exits 0 and its result must be the pipeline's result.
    let output = Command::new("sh")
        .args(["-c", "kill -s PIPE $$"])
        .pipe(Command::new("sh").args(["-c", "printf done"]))
        .output()
        .expect("pipeline");

    assert_eq!(output.code, 0);
    assert!(output.is_ok());
    assert_eq!(output.text(), "done");
    assert_eq!(output.stages[0].code, 141);
    assert_eq!(output.stages[1].code, 0);
}

#[test]
fn a_sigpipe_killed_writer_does_not_fail_the_reader() {
    if which("yes").is_none() || which("head").is_none() {
        return;
    }

    let output = Command::new("yes")
        .pipe(Command::new("head").args(["-n", "1"]))
        .output()
        .expect("pipeline");

    assert_eq!(output.code, 0);
    assert!(output.is_ok());
    assert_eq!(output.text(), "y\n");
    assert_ne!(output.stages[0].code, 0);
    assert_eq!(output.stages[1].code, 0);
}

#[test]
fn which_cache_respects_prepend_paths() {
    use std::os::unix::fs::PermissionsExt;

    let root = unique_temp_dir("neotales-which-test");
    let first = root.join("first");
    let second = root.join("second");
    fs::create_dir_all(&first).expect("create first directory");
    fs::create_dir_all(&second).expect("create second directory");
    for directory in [&first, &second] {
        let path = directory.join("probe-tool");
        fs::write(&path, "#!/bin/sh\nexit 0\n").expect("write probe");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
            .expect("make probe executable");
    }

    let from_first = which_first(
        "probe-tool",
        &WhichOptions {
            use_cache: true,
            prepend_paths: vec![first.clone()],
        },
    );
    let from_second = which_first(
        "probe-tool",
        &WhichOptions {
            use_cache: true,
            prepend_paths: vec![second.clone()],
        },
    );

    fs::remove_dir_all(&root).expect("remove test directories");

    assert_eq!(from_first, Some(first.join("probe-tool")));
    assert_eq!(from_second, Some(second.join("probe-tool")));
}

#[test]
fn which_all_finds_exact_and_glob_matches_across_directories() {
    use std::os::unix::fs::PermissionsExt;

    let root = unique_temp_dir("neotales-which-all-test");
    let first = root.join("first");
    let second = root.join("second");
    fs::create_dir_all(&first).expect("create first");
    fs::create_dir_all(&second).expect("create second");

    for path in [
        first.join("wtool-alpha"),
        first.join("wtool-beta"),
        second.join("wtool-alpha"),
        second.join("wtool-gamma"),
    ] {
        fs::write(&path, "#!/bin/sh\nexit 0\n").expect("write script");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    // Non-executable file must be ignored.
    fs::write(first.join("wtool-nonexec"), "#!/bin/sh\n").expect("write nonexec");

    let opts = WhichOptions {
        use_cache: false,
        prepend_paths: vec![first.clone(), second.clone()],
    };

    let exact = which_all("wtool-alpha", Some(&opts));
    assert_eq!(
        exact,
        vec![first.join("wtool-alpha"), second.join("wtool-alpha")]
    );

    let globbed = which_all("wtool-*", Some(&opts));
    assert_eq!(
        globbed,
        vec![
            first.join("wtool-alpha"),
            first.join("wtool-beta"),
            second.join("wtool-alpha"),
            second.join("wtool-gamma"),
        ]
    );

    let single_char = which_all("wtool-alph?", Some(&opts));
    assert_eq!(
        single_char,
        vec![first.join("wtool-alpha"), second.join("wtool-alpha")]
    );

    let direct_glob = which_all(&format!("{}/wtool-[ab]*", first.display()), None);
    assert_eq!(
        direct_glob,
        vec![first.join("wtool-alpha"), first.join("wtool-beta")]
    );

    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn logging_hooks_fire_and_detach() {
    let _guard = LOG_LOCK.lock().expect("log lock");
    let global_one = Arc::new(AtomicUsize::new(0));
    let global_two = Arc::new(AtomicUsize::new(0));
    let command_hook = Arc::new(AtomicUsize::new(0));

    let g1 = Arc::clone(&global_one);
    let h1 = add_logger(move |view: &CommandView| {
        if view.program == "echo" && view.args == ["logging-hook-probe"] {
            g1.fetch_add(1, Ordering::SeqCst);
        }
    });

    let g2 = Arc::clone(&global_two);
    let h2 = add_logger(move |view: &CommandView| {
        if view.program == "echo" && view.args == ["logging-hook-probe"] {
            g2.fetch_add(1, Ordering::SeqCst);
        }
    });

    assert!(h1.is_attached());
    assert!(h2.is_attached());

    let cmd_counter = Arc::clone(&command_hook);
    let mut cmd = Command::new("echo").arg("logging-hook-probe");
    let cmd_handle = cmd.add_logger(move |_: &CommandView| {
        cmd_counter.fetch_add(1, Ordering::SeqCst);
    });
    assert!(cmd_handle.is_attached());

    let output = cmd.output().expect("echo");
    assert_eq!(text(&output), "logging-hook-probe");
    assert_eq!(command_hook.load(Ordering::SeqCst), 1);
    assert_eq!(global_one.load(Ordering::SeqCst), 1);
    assert_eq!(global_two.load(Ordering::SeqCst), 1);

    // Detaching h1 stops it while leaving h2 active.
    h1.detach();
    assert!(!h1.is_attached());
    assert!(h2.is_attached());

    // Detaching an instance logger stops it before execution.
    let mut cmd2 = Command::new("echo").arg("logging-hook-probe");
    let cmd_counter2 = Arc::clone(&command_hook);
    let cmd_handle2 = cmd2.add_logger(move |_: &CommandView| {
        cmd_counter2.fetch_add(1, Ordering::SeqCst);
    });
    cmd_handle2.detach();
    assert!(!cmd_handle2.is_attached());
    cmd2.output().expect("echo");

    assert_eq!(command_hook.load(Ordering::SeqCst), 1);
    assert_eq!(global_one.load(Ordering::SeqCst), 1);
    assert_eq!(global_two.load(Ordering::SeqCst), 2);

    // disable_logger suppresses all hooks.
    Command::new("echo")
        .arg("logging-hook-probe")
        .disable_logger()
        .output()
        .expect("echo");
    assert_eq!(global_two.load(Ordering::SeqCst), 2);

    h2.detach();
    h2.detach(); // idempotent
    assert!(!h2.is_attached());
}

#[test]
fn which_finds_an_absolute_executable() {
    assert!(which("echo").is_some());
    assert!(which("/bin/echo").is_some());
    assert!(which("there-is-no-such-tool-here").is_none());
}

#[test]
fn error_lines_reads_stderr() {
    if which("sh").is_none() {
        return;
    }

    let output = Command::new("sh")
        .args(["-c", "echo err >&2"])
        .output()
        .expect("sh");

    assert!(output.is_ok());
    assert_eq!(output.error_lines(), ["err"]);
    assert_eq!(output.lines(), [] as [String; 0]);
}

#[test]
fn a_non_zero_exit_is_data_until_to_error_is_called() {
    if which("sh").is_none() {
        return;
    }

    let output = Command::new("sh")
        .args(["-c", "exit 3"])
        .output()
        .expect("sh");

    assert_eq!(output.code, 3);
    assert!(!output.is_ok());
    let error = output.to_error().expect_err("non-zero exit");
    assert!(error.to_string().contains("code 3"));
}

#[test]
fn status_drains_piped_stdout_without_deadlocking() {
    if which("sh").is_none() {
        return;
    }

    // Generate > 128 KiB to exceed typical OS pipe buffer capacity.
    let status = Command::new("sh")
        .args([
            "-c",
            "i=0; while [ \"$i\" -lt 4096 ]; do printf '0123456789abcdef0123456789abcdef\\n'; i=$((i + 1)); done",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .status()
        .expect("status");
    assert!(status.success());
}

#[test]
fn pipeline_exec_honors_explicit_stage_redirects() {
    if which("sh").is_none() || which("cat").is_none() {
        return;
    }

    let dir = unique_temp_dir("neotales-exec-pipe-redirect");
    fs::create_dir_all(&dir).expect("create temp dir");
    let out_path = dir.join("stage0.txt");
    let out_file = fs::File::create(&out_path).expect("create out");

    let result = Command::new("sh")
        .args(["-c", "printf 'secret\\n'"])
        .stdout(Stdio::from(out_file))
        .pipe(Command::new("cat").stdout(Stdio::piped()))
        .exec()
        .expect("pipeline exec");

    let on_disk = fs::read_to_string(&out_path).expect("read out");
    fs::remove_dir_all(&dir).expect("cleanup");

    assert!(result.is_ok());
    assert_eq!(on_disk, "secret\n");
    assert_eq!(result.stdout, [] as [u8; 0]);
}

#[test]
fn max_output_bytes_caps_capture_without_deadlocking() {
    if which("sh").is_none() {
        return;
    }

    let output = Command::new("sh")
        .args([
            "-c",
            "i=0; while [ \"$i\" -lt 4096 ]; do printf '0123456789abcdef0123456789abcdef'; i=$((i + 1)); done",
        ])
        .max_output_bytes(64)
        .output()
        .expect("capped output");

    assert!(output.is_ok());
    assert_eq!(output.stdout.len(), 64);
    assert!(output.stdout.iter().all(u8::is_ascii));
}

#[test]
fn output_exposes_both_code_and_status() {
    if which("sh").is_none() {
        return;
    }

    let ok = Command::new("sh")
        .args(["-c", "exit 0"])
        .output()
        .expect("sh ok");
    assert_eq!(ok.code, 0);
    assert_eq!(ok.status.code(), Some(0));
    assert!(ok.status.success());
    assert_eq!(ok.stages[0].status.code(), Some(0));
    assert!(!ok.stdout_truncated);
    assert!(!ok.stderr_truncated);

    let failed = Command::new("sh")
        .args(["-c", "exit 7"])
        .output()
        .expect("sh fail");
    assert_eq!(failed.code, 7);
    assert_eq!(failed.status.code(), Some(7));
    assert!(!failed.status.success());
    assert_eq!(failed.stages[0].status.code(), Some(7));
    assert!(!failed.is_ok());
}

#[test]
fn max_output_bytes_truncate_sets_truncated_flag_and_exact_boundary_does_not() {
    if which("sh").is_none() {
        return;
    }

    let exact = Command::new("sh")
        .args(["-c", "printf '0123456789abcdef'"])
        .max_output_bytes(16)
        .output()
        .expect("exact boundary");
    assert!(exact.is_ok());
    assert_eq!(exact.stdout.len(), 16);
    assert!(!exact.stdout_truncated);
    assert!(!exact.stderr_truncated);
    assert!(!exact.stages[0].stdout_truncated);

    let over = Command::new("sh")
        .args(["-c", "printf '0123456789abcdefX'"])
        .max_output_bytes(16)
        .output()
        .expect("over boundary");
    assert!(over.is_ok());
    assert_eq!(over.stdout, b"0123456789abcdef");
    assert!(over.stdout_truncated);
    assert!(!over.stderr_truncated);
    assert!(over.stages[0].stdout_truncated);
}

#[test]
fn fail_on_output_limit_aborts_with_output_too_large_for_stdout_and_stderr() {
    if which("sh").is_none() {
        return;
    }

    let err_out = Command::new("sh")
        .args(["-c", "printf '0123456789abcdefX'"])
        .max_output_bytes(16)
        .fail_on_output_limit(true)
        .output()
        .expect_err("stdout overflow");
    assert!(matches!(
        err_out,
        Error::OutputTooLarge {
            stream: OutputStream::Stdout,
            limit: 16,
            ..
        }
    ));

    let err_err = Command::new("sh")
        .args(["-c", "printf '0123456789abcdefX' >&2"])
        .max_output_bytes(16)
        .output_limit_policy(OutputLimitPolicy::Abort)
        .output()
        .expect_err("stderr overflow");
    assert!(matches!(
        err_err,
        Error::OutputTooLarge {
            stream: OutputStream::Stderr,
            limit: 16,
            ..
        }
    ));
}

#[test]
fn fail_on_output_limit_kills_descendant_holding_pipes() {
    if which("sh").is_none() || which("sleep").is_none() {
        return;
    }

    let start = Instant::now();
    let err = Command::new("sh")
        .args(["-c", "sleep 30 & printf '0123456789abcdefX'"])
        .max_output_bytes(16)
        .fail_on_output_limit(true)
        .output()
        .expect_err("descendant pipe overflow");
    let elapsed = start.elapsed();

    assert!(matches!(
        err,
        Error::OutputTooLarge {
            stream: OutputStream::Stdout,
            limit: 16,
            ..
        }
    ));
    assert!(
        elapsed < Duration::from_secs(5),
        "overflow waited for descendant holding pipes: {elapsed:?}"
    );
}

#[test]
fn timeout_kills_process_tree_and_returns_timed_out() {
    if which("sh").is_none() || which("sleep").is_none() {
        return;
    }

    let start = Instant::now();
    let err = Command::new("sh")
        .args(["-c", "sleep 30 & wait"])
        .timeout(Duration::from_millis(150))
        .output()
        .expect_err("timed out");
    let elapsed = start.elapsed();

    assert!(matches!(err, Error::TimedOut { .. }));
    assert!(
        elapsed < Duration::from_secs(5),
        "timeout waited for child tree: {elapsed:?}"
    );
}

#[test]
fn quiet_honors_timeout() {
    if which("sh").is_none() || which("sleep").is_none() {
        return;
    }

    let start = Instant::now();
    let err = Command::new("sh")
        .args(["-c", "sleep 30 & wait"])
        .timeout(Duration::from_millis(150))
        .quiet()
        .expect_err("quiet timed out");
    let elapsed = start.elapsed();

    assert!(matches!(err, Error::TimedOut { .. }));
    assert!(
        elapsed < Duration::from_secs(5),
        "quiet timeout waited for child tree: {elapsed:?}"
    );
}

#[test]
fn logger_hooks_fire_on_isolated_commands() {
    let seen = Arc::new(AtomicUsize::new(0));
    let seen_ref = Arc::clone(&seen);

    let mut cmd = Command::new("echo")
        .arg("isolated-log-check")
        .isolate_process_tree(true);
    let _handle = cmd.add_logger(move |view: &CommandView| {
        if view.program == "echo" && view.args == ["isolated-log-check"] {
            seen_ref.fetch_add(1, Ordering::SeqCst);
        }
    });

    let output = cmd.output().expect("isolated echo");
    assert!(output.is_ok());
    assert_eq!(seen.load(Ordering::SeqCst), 1);
}

static LOG_LOCK: Mutex<()> = Mutex::new(());
