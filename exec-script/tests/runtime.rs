//! Regression tests for shared budgets, stream routing, and scope boundaries.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use neotales_exec_script::{ArithmeticErrorKind, Error, Runner};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "vrun-runtime-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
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
#[ignore = "child fixture; invoked with file redirections"]
fn native_append_child() {
    use std::io::{Read as _, Write as _};

    let mut input = Vec::new();
    std::io::stdin().read_to_end(&mut input).unwrap();
    std::io::stdout().write_all(&input).unwrap();
}

#[test]
fn external_append_preserves_existing_file_contents() {
    let dir = Scratch::new();
    fs::write(dir.0.join("output"), b"existing prefix\n").unwrap();
    fs::write(dir.0.join("input"), b"appended by native child\n").unwrap();
    let exe = std::env::current_exe().unwrap();
    let result = dir
        .runner()
        .fail_fast(true)
        .env("CHILD", exe.to_str().unwrap())
        .output(r#""$CHILD" --ignored --exact native_append_child < input >> output"#)
        .unwrap();
    assert!(result.is_ok(), "{}", result.error_text());
    let on_disk = fs::read_to_string(dir.0.join("output")).unwrap();
    assert!(on_disk.starts_with("existing prefix\n"));
    // The native test harness also writes to stdout; check the fixture's canary.
    assert!(on_disk.contains("appended by native child\n"));
}

#[test]
#[ignore = "child fixture; stdin must be a controlled open pipe"]
fn inherited_stdin_child() {
    let runner = Runner::new().env_clear().timeout(Duration::from_millis(25));
    assert!(matches!(
        runner.run("cat"),
        Err(Error::BoundedInheritedStdin)
    ));
}

#[test]
fn deadline_does_not_wait_for_inherited_stdin_eof() {
    use std::process::{Command, Stdio};
    let (read, write) = std::io::pipe().unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "inherited_stdin_child"])
        .stdin(Stdio::from(read))
        .spawn()
        .unwrap();
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            drop(write); // The runner returned even though the pipe never reached EOF.
            assert!(status.success());
            break;
        }
        if started.elapsed() >= Duration::from_secs(1) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("bounded fallback waited for stdin EOF");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn stage_budget_includes_concurrent_nested_pipelines() {
    let runner = Runner::new().env_clear();
    let flat = "true | ".repeat(63) + "true";
    assert_eq!(runner.output(&flat).unwrap().code, 0);
    assert!(matches!(
        runner.output(&("true | ".to_owned() + &flat)),
        Err(Error::WorkerLimit)
    ));
    assert!(matches!(
        runner.output(&("(true | true) | ".to_owned() + &"true | ".repeat(62) + "true")),
        Err(Error::WorkerLimit),
    ));
    assert_eq!(runner.output("true | true\ntrue | true").unwrap().code, 0);
}

#[test]
fn environment_budget_includes_initial_values_writes_and_live_forks() {
    const MIB: usize = 1024 * 1024;
    let large = "x".repeat(9 * MIB);
    let runner = Runner::new().env_clear().env("BIG", &large);
    assert!(matches!(
        runner.clone().env("EXTRA", &large).output("true"),
        Err(Error::EnvironmentLimit),
    ));
    assert!(matches!(
        runner.output("EXTRA=$BIG"),
        Err(Error::EnvironmentLimit)
    ));
    assert!(matches!(
        runner.output("(SMALL=local)"),
        Err(Error::EnvironmentLimit)
    ));
    assert!(runner.output("unset BIG\nSMALL=local").is_ok());
}

#[test]
fn fallback_capture_reports_exact_and_over_limit_per_stream() {
    let runner = Runner::new().env_clear();
    let source = "printf abcdefghijklmnopqr\nabsent";
    let exact = runner.clone().max_output_bytes(18).output(source).unwrap();
    assert_eq!(exact.stdout, b"abcdefghijklmnopqr");
    assert_eq!(exact.stderr, b"command not found\n");
    assert!(!exact.stdout_truncated() && !exact.stderr_truncated());
    let both = runner.max_output_bytes(17).output(source).unwrap();
    assert_eq!(both.stdout, b"abcdefghijklmnopq");
    assert_eq!(both.stderr, b"command not found");
    assert!(both.stdout_truncated() && both.stderr_truncated());
}

#[cfg(unix)]
#[test]
fn external_capture_reports_exact_and_over_limit_per_stream() {
    let dir = Scratch::new();
    let runner = dir.runner().max_output_bytes(2);
    let exact = runner
        .output("/bin/sh -c 'printf ab; printf cd >&2'")
        .unwrap();
    assert_eq!(exact.stdout, b"ab");
    assert_eq!(exact.stderr, b"cd");
    assert!(!exact.stdout_truncated() && !exact.stderr_truncated());
    let over = runner
        .output("/bin/sh -c 'printf abc; printf cde >&2'")
        .unwrap();
    assert_eq!(over.stdout, exact.stdout);
    assert_eq!(over.stderr, exact.stderr);
    assert!(over.stdout_truncated() && over.stderr_truncated());

    let exact = runner
        .output("/bin/sh -c 'printf a; printf b >&2' 2>&1")
        .unwrap();
    let over = runner
        .output("/bin/sh -c 'printf a; printf bc >&2' 2>&1")
        .unwrap();
    assert_eq!(over.stdout, exact.stdout);
    assert_eq!(over.stdout, b"ab");
    assert!(!exact.stdout_truncated() && over.stdout_truncated() && !over.stderr_truncated());

    let exact = runner
        .output("/bin/sh -c 'printf a; printf b >&2' 1>&2")
        .unwrap();
    let over = runner
        .output("/bin/sh -c 'printf a; printf bc >&2' 1>&2")
        .unwrap();
    assert_eq!(exact.stderr, b"ab");
    assert_eq!(over.stderr, exact.stderr);
    assert_eq!(over.stdout, b"");
    assert!(!exact.stderr_truncated() && over.stderr_truncated() && !over.stdout_truncated());
}

#[cfg(unix)]
#[test]
fn merged_external_capture_timeout_kills_grandchild_after_leader_exits() {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    let dir = Scratch::new();
    let start = Instant::now();
    let result = dir
        .runner()
        .timeout(Duration::from_millis(150))
        .output("/bin/sh -c '/bin/sleep 10 & echo $! > grandchild; exit 0' 2>&1");
    let elapsed = start.elapsed();
    let pid: i32 = fs::read_to_string(dir.0.join("grandchild"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(pid > 1);
    let pid_arg = pid.to_string();
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        if kill(Pid::from_raw(pid), None) == Err(nix::errno::Errno::ESRCH) {
            break;
        }
        // PID existence alone is not a liveness check: reaping the orphan is up to init.
        let ps = std::process::Command::new("/bin/ps")
            .args(["-o", "stat=", "-p", &pid_arg])
            .output()
            .unwrap();
        if ps.stdout.trim_ascii_start().starts_with(b"Z")
            || kill(Pid::from_raw(pid), None) == Err(nix::errno::Errno::ESRCH)
        {
            break;
        }
        if Instant::now() >= deadline {
            let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
            panic!("grandchild still running after merged capture timed out");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(matches!(result, Err(Error::Timeout)), "{result:?}");
    assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
}

#[cfg(unix)]
#[test]
fn external_substitution_enforces_independent_capture_policies() {
    let dir = Scratch::new();
    let runner = dir.runner().max_output_bytes(2);
    let result = runner
        .output(r#"echo "$(/bin/sh -c 'printf abc; printf def >&2')""#)
        .unwrap();
    assert_eq!(result.stdout, b"ab");
    assert_eq!(result.stderr, b"de");
    assert!(result.stdout_truncated() && result.stderr_truncated());

    let oversized = fs::File::create(dir.0.join("large")).unwrap();
    oversized.set_len(17 * 1024 * 1024).unwrap();
    drop(oversized);
    for source in [
        r#"echo "$(/bin/cat large)""#,
        r#"echo "$(/bin/cat large 2>&1)""#,
    ] {
        assert!(matches!(
            runner.output(source),
            Err(Error::IntermediateLimit)
        ));
    }
}

#[cfg(unix)]
#[test]
fn external_materialized_input_streams_and_joins_when_the_child_stops_reading() {
    let dir = Scratch::new();
    let bytes = "x".repeat(512 * 1024);
    fs::write(dir.0.join("large"), &bytes).unwrap();
    let runner = dir.runner();
    let output = runner.output("/bin/cat < (cat large)").unwrap();
    assert_eq!(output.stdout, bytes.as_bytes());
    assert_eq!(
        runner
            .output("/bin/sh -c 'exit 0' < (cat large)")
            .unwrap()
            .code,
        0
    );
    assert!(matches!(
        runner
            .timeout(Duration::from_millis(250))
            .output("/bin/sh -c 'exec /bin/sleep 5' < (cat large)"),
        Err(Error::Timeout),
    ));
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

    #[cfg(target_os = "macos")]
    {
        fs::write(&echo, "printf native-shell-fallback").unwrap();
        let result = runner.output("echo").unwrap();
        assert_eq!(result.code, 0);
        assert_eq!(result.stdout, b"native-shell-fallback");
    }

    // Linux returns ENOEXEC; macOS returns EBADEXEC/EBADARCH without posix_spawnp's shell fallback.
    let header: Vec<u8> = [0xfeed_facf_u32, 0, 0, 2, 1, 1024, 0, 0]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    fs::write(&echo, header).unwrap();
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

#[test]
fn rm_rejects_every_empty_or_terminal_dot_operand_before_effects() {
    let dir = Scratch::new();
    // Even if validation regresses, the parent in `rm -rf ..` is disposable.
    let cwd = dir.0.join("cwd");
    fs::create_dir_all(cwd.join("sub")).unwrap();
    fs::write(cwd.join("keep"), b"cwd").unwrap();
    fs::write(cwd.join("sub/keep"), b"subdir").unwrap();
    let runner = dir.runner().current_dir(&cwd);
    for bad in [r#""""#, ".", "..", "sub/.", "sub/.."] {
        for earlier in ["", "keep "] {
            let output = runner.output(&format!("rm -rf {earlier}{bad}")).unwrap();
            assert_eq!(output.code, 1, "operand {bad}");
            assert_eq!(fs::read(cwd.join("keep")).unwrap(), b"cwd");
            assert_eq!(fs::read(cwd.join("sub/keep")).unwrap(), b"subdir");
        }
    }
}

#[test]
fn filesystem_fallbacks_reject_empty_cp_mv_and_touch_operands() {
    let dir = Scratch::new();
    fs::write(dir.0.join("src"), b"source").unwrap();
    let runner = dir.runner();
    for source in [
        r#"cp "" dst"#,
        r#"cp src """#,
        r#"mv "" dst"#,
        r#"mv src """#,
        r#"touch """#,
        r#"touch dst """#,
    ] {
        assert_eq!(runner.output(source).unwrap().code, 1, "{source}");
    }
    assert!(!dir.0.join("dst").exists());
    assert_eq!(fs::read(dir.0.join("src")).unwrap(), b"source");
}

#[cfg(unix)]
#[test]
fn filesystem_fallbacks_do_not_follow_links_with_trailing_separators() {
    use std::os::unix::fs::symlink;

    for source in [
        "rm -rf dir-link/",
        "mv src dir-link/",
        "cp src dir-link/",
        "touch dir-link/",
        "touch file-link/",
    ] {
        let dir = Scratch::new();
        fs::create_dir(dir.0.join("target")).unwrap();
        let keep = dir.0.join("target/keep");
        fs::write(&keep, b"keep").unwrap();
        fs::File::options()
            .write(true)
            .open(&keep)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(1_000)))
            .unwrap();
        let modified = keep.metadata().unwrap().modified().unwrap();
        fs::write(dir.0.join("src"), b"source").unwrap();
        symlink("target", dir.0.join("dir-link")).unwrap();
        symlink("target/keep", dir.0.join("file-link")).unwrap();

        assert_eq!(dir.runner().output(source).unwrap().code, 1, "{source}");
        assert_eq!(fs::read(&keep).unwrap(), b"keep", "{source}");
        assert_eq!(keep.metadata().unwrap().modified().unwrap(), modified);
        assert_eq!(fs::read_dir(dir.0.join("target")).unwrap().count(), 1);
        assert_eq!(fs::read(dir.0.join("src")).unwrap(), b"source");
        assert!(dir.0.join("dir-link").is_symlink());
        assert!(dir.0.join("file-link").is_symlink());
    }
}

#[test]
fn trailing_separators_preserve_directory_requirements() {
    let dir = Scratch::new();
    fs::write(dir.0.join("victim"), b"victim").unwrap();
    fs::write(dir.0.join("src"), b"source").unwrap();
    fs::write(dir.0.join("dest"), b"destination").unwrap();
    let runner = dir.runner();

    for command in ["rm victim/", "rm -f victim/", "rm -rf victim/"] {
        assert_eq!(runner.output(command).unwrap().code, 1, "{command}");
        assert_eq!(fs::read(dir.0.join("victim")).unwrap(), b"victim");
    }
    for command in [
        "mv -f victim dest/",
        "mv victim/ dest",
        "mv victim absent/",
        "cp victim dest/",
        "cp victim/ dest",
        "cp victim absent/",
        "touch absent/",
        "touch victim/",
    ] {
        assert_eq!(runner.output(command).unwrap().code, 1, "{command}");
        assert_eq!(fs::read(dir.0.join("victim")).unwrap(), b"victim");
        assert_eq!(fs::read(dir.0.join("dest")).unwrap(), b"destination");
        assert!(!dir.0.join("absent").exists());
    }
    assert_eq!(runner.output("rm -f missing/").unwrap().code, 0);

    fs::create_dir(dir.0.join("realdir")).unwrap();
    fs::write(dir.0.join("realdir/keep"), b"keep").unwrap();
    assert_eq!(runner.output("cp src realdir/").unwrap().code, 0);
    assert_eq!(fs::read(dir.0.join("realdir/src")).unwrap(), b"source");
    fs::remove_file(dir.0.join("realdir/src")).unwrap();
    assert_eq!(runner.output("mv src realdir/").unwrap().code, 0);
    assert_eq!(fs::read(dir.0.join("realdir/src")).unwrap(), b"source");
    assert_eq!(runner.output("rm -rf realdir/").unwrap().code, 0);
    assert!(!dir.0.join("realdir").exists());
}

#[cfg(unix)]
#[test]
fn filesystem_fallbacks_reject_link_and_special_destinations_and_strip_special_mode_bits() {
    use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _, symlink};
    let dir = Scratch::new();
    let src = dir.0.join("src");
    fs::write(&src, b"source").unwrap();
    #[cfg(target_os = "macos")]
    let mode = 0o4755;
    #[cfg(not(target_os = "macos"))]
    let mode = 0o7755;
    fs::set_permissions(&src, fs::Permissions::from_mode(mode)).unwrap();
    fs::create_dir(dir.0.join("target")).unwrap();
    symlink("target", dir.0.join("dir-link")).unwrap();
    symlink("src", dir.0.join("file-link")).unwrap();
    let fifo = dir.0.join("pipe");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRUSR).unwrap();

    let runner = dir.runner();
    for source in [
        "cp src file-link",
        "cp src pipe",
        "mv src dir-link",
        "touch file-link",
        "touch pipe",
    ] {
        assert_eq!(runner.output(source).unwrap().code, 1, "{source}");
    }
    assert!(!dir.0.join("target/src").exists());
    assert!(fifo.symlink_metadata().unwrap().file_type().is_fifo());
    assert_ne!(src.metadata().unwrap().permissions().mode() & 0o7000, 0);
    assert_eq!(runner.output("cp src copy").unwrap().code, 0);
    assert_eq!(
        dir.0.join("copy").metadata().unwrap().permissions().mode() & 0o7777,
        0o755
    );
}
