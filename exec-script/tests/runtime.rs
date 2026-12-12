//! Regression tests for shared budgets, stream routing, and scope boundaries.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use neotales_exec_script::{ArithmeticErrorKind, Error, Runner};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "vrun-runtime-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn runner(&self) -> Runner {
        Runner::new().env_clear().current_dir(&self.0)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn pipeline_streams_beyond_kernel_buffer_and_capture_cap() {
    let dir = Scratch::new();
    let large = "wide-input".repeat(32_768);
    fs::write(dir.0.join("input"), &large).unwrap();
    let result = dir
        .runner()
        .max_output_bytes(1)
        .output(
            "cat input | cat | cat > streamed\n\
         cat < (cat input) > substitution\n\
         (cat input) > grouped\n\
         cat input",
        )
        .unwrap();
    assert_eq!(result.stdout, b"w");
    for file in ["streamed", "substitution", "grouped"] {
        assert_eq!(fs::read_to_string(dir.0.join(file)).unwrap(), large);
    }
}

#[test]
fn intermediate_overflow_is_not_a_catchable_exit_status() {
    let dir = Scratch::new();
    let input = fs::File::create(dir.0.join("oversized")).unwrap();
    input.set_len(17 * 1024 * 1024).unwrap();
    drop(input);
    let err = dir
        .runner()
        .max_output_bytes(0)
        .output("try { cat < (cat oversized) } catch { true }")
        .unwrap_err();
    assert!(matches!(err, Error::IntermediateLimit));
}

#[test]
fn stages_isolate_environment_cwd_loop_policy_and_arguments() {
    let dir = Scratch::new();
    let result = dir
        .runner()
        .arg("first")
        .output(
            "mkdir sub\n\
         NAME=original\n\
         (export NAME=stage; cd sub; set -e; shift; echo \"$NAME-$#\") | cat\n\
         export NAME=stage | cat\n\
         echo \"$NAME-$#\"\n\
         shift\n\
         echo \"$#\"\n\
         cd sub\n\
         touch changed",
        )
        .unwrap();
    assert_eq!(result.lines(), ["stage-0", "original-1", "0"]);
    assert_eq!(result.env["NAME"], "original");
    assert!(dir.0.join("sub/changed").is_file());
}

#[test]
fn redirections_apply_before_effects_and_capture_substitution_diagnostics() {
    let dir = Scratch::new();
    fs::write(dir.0.join("old"), "to truncate").unwrap();
    let err = dir
        .runner()
        .output("touch unexpected > old < missing")
        .unwrap_err();
    assert!(matches!(err, Error::Io { .. }));
    assert!(!dir.0.join("unexpected").exists());
    assert_eq!(fs::read(dir.0.join("old")).unwrap(), b"");

    let result = dir
        .runner()
        .output(
            "echo \"$(absent)\" 2> sub-errors > /dev/null\n\
         cat <<< 'abc' > text\n\
         cat - - < text\n\
         cat < /dev/null\n\
         cat nonexistent 2>&1 > /dev/null",
        )
        .unwrap();
    assert_eq!(result.stdout, b"abc\ncat: could not open input\n");
    assert_eq!(result.stderr, b"");
    assert_eq!(
        fs::read(dir.0.join("sub-errors")).unwrap(),
        b"command not found\n"
    );
}

#[test]
fn runtime_facts_cannot_be_written_via_any_script_path() {
    let dir = Scratch::new();
    fs::write(dir.0.join("bad.env"), "VAEL_OS=bad\n").unwrap();
    let runner = dir.runner().env("VAEL_OS", "should be ignored");
    for source in [
        "VAEL_OS=bad",
        "VAEL_OS=bad true",
        "for VAEL_OS in word { true }",
        "export VAEL_OS",
        "export VAEL_OS=bad",
        "unset VAEL_OS",
        "dotenv bad.env",
        "echo ${VAEL_OS:=bad}",
    ] {
        assert!(
            matches!(runner.output(source), Err(Error::ReadOnlyVariable)),
            "{source}"
        );
    }
    let result = runner
        .output("printf '%s\\n' $VAEL_OS \"$1\" \"$0\"")
        .unwrap();
    assert_eq!(result.lines(), [std::env::consts::OS, "", "vrun"]);
    assert!(!result.env.contains_key("VAEL_OS"));
}

#[test]
fn timeout_across_groups_and_pipes_is_shared() {
    let dir = Scratch::new();
    let source = "sleep 50ms\ntry { (sleep 1 | cat) } catch { true }";
    let error = dir
        .runner()
        .timeout(Duration::from_millis(100))
        .output(source)
        .unwrap_err();
    assert!(matches!(error, Error::Timeout));
}

#[test]
fn nested_arithmetic_runtime_error_has_outer_coordinates() {
    let dir = Scratch::new();
    let err = dir
        .runner()
        .output("true\necho $(printf %s $((1/0)))")
        .unwrap_err();
    let Error::Arithmetic(error) = err else {
        panic!("unexpected error: {err}")
    };
    assert_eq!(error.kind, ArithmeticErrorKind::DivisionByZero);
    assert_eq!((error.span.line, error.span.column), (2, 22));
}

#[cfg(unix)]
#[test]
fn external_path_shadow_and_enoexec_use_the_resolved_file() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = Scratch::new();
    fs::create_dir(dir.0.join("bin")).unwrap();
    let echo = dir.0.join("bin/echo");
    fs::write(
        &echo,
        "#!/bin/sh\nprintf 'stdout\\n'\nprintf 'stderr\\n' >&2\n",
    )
    .unwrap();
    fs::set_permissions(&echo, fs::Permissions::from_mode(0o700)).unwrap();
    let runner = dir.runner().env("PATH", "bin");
    let result = runner.output("echo 2>&1 > out\ncat out\n").unwrap();
    assert_eq!(result.lines(), ["stderr", "stdout"]);
    let result = runner.output("echo 2>&1").unwrap();
    assert_eq!(result.lines(), ["stdout", "stderr"]);
    assert_eq!(result.stderr, [] as [u8; 0]);

    fs::write(&echo, "not an executable format").unwrap();
    let result = runner.output("echo 2> error").unwrap();
    assert_eq!(result.code, 126);
    assert!(result.stdout.is_empty() && result.stderr.is_empty());
    assert_eq!(
        fs::read(dir.0.join("error")).unwrap(),
        b"command could not be executed\n"
    );
}

#[test]
fn filesystem_fallbacks_validate_before_effects_and_preserve_data() {
    let dir = Scratch::new();
    fs::write(dir.0.join("original"), "original data").unwrap();
    let result = dir
        .runner()
        .output(
            "sleep -- 0ms\n\
         touch original -wrong || echo touch-denied\n\
         rm -rf original -wrong || echo rm-denied\n\
         cp original original || echo self-denied\n\
         mkdir -p tree/input\n\
         cp original tree/input\n\
         cp -R tree backup\n\
         printf replacement > move-input\n\
         mv -f move-input backup/input/original\n\
         touch backup/input/original\n\
         cat backup/input/original\n\
         rm -rf tree\n\
         touch -- -operand",
        )
        .unwrap();
    assert_eq!(
        result.lines(),
        ["touch-denied", "rm-denied", "self-denied", "replacement"]
    );
    assert_eq!(
        fs::read_to_string(dir.0.join("original")).unwrap(),
        "original data"
    );
    assert!(!dir.0.join("tree").exists());
    assert!(dir.0.join("-operand").is_file());
}
