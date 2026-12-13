//! Portable behaviour tests that run real processes.

mod support;

use std::ffi::OsStr;
use std::fs;
use std::io::{Read as _, Write as _};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use neotales_exec::{Command, CommandView, Error, OutputStream, add_logger};
use support::{shell, write};

fn current_test(mode: &str) -> Command {
    Command::new(std::env::current_exe().expect("current test executable"))
        .args(["--ignored", "--exact", "subprocess", "--nocapture"])
        .env("NEOTALES_EXEC_TEST_MODE", mode)
}

#[test]
#[ignore = "child fixture; invoked by portable integration tests"]
fn subprocess() {
    match std::env::var("NEOTALES_EXEC_TEST_MODE").as_deref() {
        Ok("copy") => {
            std::io::copy(&mut std::io::stdin().lock(), &mut std::io::stdout().lock()).unwrap();
        }
        Ok("large") => {
            let chunk = [b'x'; 8192];
            for _ in 0..32 {
                std::io::stdout().write_all(&chunk).unwrap();
                std::io::stderr().write_all(&chunk).unwrap();
            }
        }
        Ok("tree" | "overflow-tree" | "locked-tree") => {
            let mode = std::env::var("NEOTALES_EXEC_TEST_MODE").unwrap();
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "subprocess", "--nocapture"])
                .env(
                    "NEOTALES_EXEC_TEST_MODE",
                    if mode == "locked-tree" {
                        "locked-sleep"
                    } else {
                        "sleep"
                    },
                )
                .spawn()
                .unwrap();
            if mode == "overflow-tree" {
                std::io::stdout().write_all(&[b'x'; 4096]).unwrap();
            }
            // The child keeps the inherited pipe open after this process exits.
            drop(child);
        }
        Ok("locked-sleep") => {
            let mut file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(std::env::var_os("NEOTALES_EXEC_TEST_LOCK").unwrap())
                .unwrap();
            file.lock().unwrap();
            file.write_all(b"ready").unwrap();
            std::thread::sleep(Duration::from_secs(4));
            drop(file);
        }
        Ok("sleep") => std::thread::sleep(Duration::from_secs(4)),
        #[cfg(unix)]
        Ok("pgid") => println!("pgid={}", nix::unistd::getpgrp()),
        #[cfg(unix)]
        Ok("check-pgid") => {
            let expected = std::env::var("NEOTALES_EXEC_TEST_PGID").unwrap();
            assert_eq!(
                nix::unistd::getpgrp().as_raw(),
                expected.parse::<i32>().unwrap()
            );
        }
        _ => (),
    }
}

#[test]
fn capture_and_stage_views_share_buffers() {
    let mut output = shell(
        "printf hello; printf err >&2",
        "<nul set /p \"=hello\"& <nul set /p \"=err\" 1>&2& exit /b 0",
    )
    .output()
    .unwrap();
    assert_eq!(output.stdout, b"hello");
    assert_eq!(output.stderr, b"err");
    assert!(output.is_ok());
    assert_eq!(output.stage_count(), 1);
    assert_eq!(output.stages().rev().len(), 1);
    assert!(std::ptr::eq(
        output.last_stage().stdout,
        output.stdout.as_slice()
    ));
    assert!(std::ptr::eq(
        output.stage(0).unwrap().stderr,
        output.stderr.as_slice()
    ));
    assert!(output.stage(1).is_none());
    output.stdout.fill(0);
    output.stderr.fill(0);
    assert_eq!(output.last_stage().stdout, &[0; 5]);
    assert_eq!(output.last_stage().stderr, &[0; 3]);
}

#[test]
fn parse_is_strict_and_literal() {
    let command = Command::parse("echo 'hello world' '$HOME' '$(x)'").unwrap();
    assert_eq!(command.get_program(), "echo");
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        ["hello world", "$HOME", "$(x)"]
    );
    for input in ["", "'' echo", "\"\""] {
        assert!(matches!(Command::parse(input), Err(Error::EmptyCommand)));
    }
    let Err(Error::Parse(error)) = Command::parse("é 'unterminated") else {
        panic!("the opening quote must be rejected");
    };
    assert_eq!(error.offset(), 3);
}

#[test]
fn environment_inspection_and_child_delivery() {
    let command = shell(
        "printf '%s|%s' \"$PROBE_KEEP\" \"${PROBE_REMOVE:-removed}\"",
        "<nul set /p \"=%PROBE_KEEP%|removed\"& if defined PROBE_REMOVE exit /b 8& exit /b 0",
    )
    .env("PROBE_KEEP", "one")
    .envs([("PROBE_REMOVE", "gone"), ("PROBE_KEEP", "two")])
    .env_remove("PROBE_REMOVE")
    .current_dir(std::env::current_dir().unwrap());

    assert_eq!(command.get_env("PROBE_KEEP"), Some(OsStr::new("two")));
    assert_eq!(command.get_env("PROBE_REMOVE"), None);
    assert_eq!(
        command.get_envs().collect::<Vec<_>>(),
        [
            (OsStr::new("PROBE_KEEP"), Some(OsStr::new("two"))),
            (OsStr::new("PROBE_REMOVE"), None)
        ]
    );
    assert_eq!(
        command.get_current_dir(),
        Some(std::env::current_dir().unwrap().as_path())
    );
    let output = command.output().unwrap();
    assert!(output.is_ok());
    assert_eq!(output.stdout, b"two|removed");
    assert_eq!(
        write("x")
            .env("PROBE_KEEP", "one")
            .env_clear()
            .get_envs()
            .len(),
        0
    );
}

#[test]
fn explicit_stdio_is_not_replaced_by_capture() {
    let output = shell(
        "printf visible; printf concealed >&2",
        "<nul set /p \"=visible\"& <nul set /p \"=concealed\" 1>&2& exit /b 0",
    )
    .stderr(Stdio::null())
    .max_output_bytes(7)
    .fail_on_output_limit(true)
    .output()
    .unwrap();
    assert_eq!(output.stdout, b"visible");
    assert_eq!(output.stderr, b"");
    assert!(!output.stderr_truncated);
    assert_eq!(
        write("x").stdout(Stdio::null()).output().unwrap().stdout,
        b""
    );
}

#[test]
fn run_and_quiet_discard_explicit_output_capture() {
    let out = write("inherited")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .run()
        .unwrap();
    assert!(out.is_ok());
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
    let out = current_test("large")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .quiet()
        .unwrap();
    assert!(out.is_ok());
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
}

#[test]
fn raw_spawn_delivers_pipes_to_the_caller_and_ignores_managed_timeout() {
    let mut child = write("spawned")
        .timeout(Duration::ZERO)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut output)
        .unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(output, "spawned");
}

#[test]
fn two_stage_and_three_stage_pipelines_forward_output() {
    let out = write("transport")
        .pipe(current_test("copy"))
        .output()
        .unwrap();
    assert_eq!(out.stage_count(), 2);
    assert_eq!(out.stage(0).unwrap().code, 0);
    assert_eq!(out.stage(0).unwrap().stdout, b"");
    assert!(out.text().contains("transport"));

    let out = current_test("large")
        .stderr(Stdio::null())
        .pipe(current_test("copy"))
        .pipe(current_test("copy"))
        .max_output_bytes(64)
        .output()
        .unwrap();
    assert_eq!(out.stage_count(), 3);
    assert_eq!(out.stdout.len(), 64);
    assert!(out.stdout_truncated);
}

#[test]
fn exec_pipeline_explicit_stdin_and_stdout_take_precedence() {
    let inherited = write("transport")
        .pipe(current_test("copy").stdout(Stdio::piped()))
        .exec()
        .unwrap();
    assert!(inherited.text().contains("transport"));
    let discard = write("transport")
        .stdout(Stdio::null())
        .pipe(current_test("copy").stdout(Stdio::piped()))
        .exec()
        .unwrap();
    assert!(!discard.text().contains("transport"));
    let disconnected = write("transport")
        .pipe(
            current_test("copy")
                .stdin(Stdio::null())
                .stdout(Stdio::piped()),
        )
        .output()
        .unwrap();
    assert!(!disconnected.text().contains("transport"));
}

#[test]
fn output_and_status_preserve_the_native_exit_code() {
    let exit = || shell("exit 7", "exit /b 7");
    let output = exit().output().unwrap();
    assert_eq!(output.status.code(), Some(7));
    assert_eq!(output.code, 7);
    assert_eq!(output.last_stage().status.code(), Some(7));
    assert!(!output.is_ok());
    assert!(matches!(
        output.to_error(),
        Err(Error::Failed { code: 7, .. })
    ));
    assert_eq!(exit().status().unwrap().code(), Some(7));
}

#[cfg(unix)]
#[test]
fn signals_preserve_native_status_and_only_the_last_stage_controls_success() {
    use std::os::unix::process::ExitStatusExt;

    let signalled = || Command::new("/bin/sh").args(["-c", "kill -s PIPE $$"]);
    let out = signalled().pipe(write("done")).output().unwrap();
    assert!(out.is_ok());
    assert_eq!(out.stage(0).unwrap().status.signal(), Some(13));
    assert_eq!(out.stage(0).unwrap().code, 141);
    assert!(
        matches!(signalled().output(), Err(Error::Terminated { status, .. }) if status.signal() == Some(13))
    );
    assert_eq!(signalled().status().unwrap().signal(), Some(13));
}

#[test]
fn status_drains_piped_stdout_and_stderr_without_retaining() {
    assert!(
        current_test("large")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .max_output_bytes(0)
            .fail_on_output_limit(true)
            .timeout(Duration::from_secs(10))
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn unowned_piped_stdin_delivers_eof() {
    let output = current_test("copy")
        .stdin(Stdio::piped())
        .timeout(Duration::from_secs(2))
        .output()
        .unwrap();
    assert!(output.is_ok());
}

#[test]
fn capture_limit_counts_exact_bytes_and_drains_the_remainder() {
    let output = current_test("large").max_output_bytes(64).output().unwrap();
    assert!(output.is_ok());
    assert_eq!(output.stdout.len(), 64);
    assert_eq!(output.stderr.len(), 64);
    assert!(output.stdout_truncated && output.stderr_truncated);

    let exact = write("abc").max_output_bytes(3).output().unwrap();
    assert_eq!(exact.stdout, b"abc");
    assert!(!exact.stdout_truncated);
    let over = write("abcd").max_output_bytes(3).output().unwrap();
    assert_eq!(over.stdout, b"abc");
    assert!(over.last_stage().stdout_truncated);
}

#[test]
fn merged_stderr_shares_stdout_order_and_limit() {
    let command = || {
        shell(
            "printf a; printf b >&2; printf c; printf d >&2",
            "<nul set /p \"=a\"& <nul set /p \"=b\" 1>&2& <nul set /p \"=c\"& <nul set /p \"=d\" 1>&2& exit /b 0",
        )
        .merge_stderr(true)
        .max_stderr_bytes(0)
        .fail_on_stderr_limit(true)
    };
    let exact = command().max_stdout_bytes(4).output().unwrap();
    assert_eq!(exact.stdout, b"abcd");
    assert_eq!(exact.stderr, b"");
    assert!(!exact.stdout_truncated && !exact.stderr_truncated);
    let over = command().max_stdout_bytes(3).exec().unwrap();
    assert_eq!(over.stdout, b"abc");
    assert!(over.stdout_truncated && !over.stderr_truncated);
    let err = command()
        .max_stdout_bytes(3)
        .fail_on_stdout_limit(true)
        .output()
        .unwrap_err();
    assert!(matches!(
        err,
        Error::OutputTooLarge {
            stream: OutputStream::Stdout,
            limit: 3,
            ..
        }
    ));
    let piped = command()
        .max_stdout_bytes(0)
        .fail_on_stdout_limit(true)
        .pipe(current_test("copy"))
        .output()
        .unwrap();
    assert!(piped.text().contains("abcd"));
    assert_eq!(piped.stage(0).unwrap().stderr, b"");
}

#[cfg(unix)]
fn process_group_probe(mode: &str) -> Command {
    current_test(mode)
        .ignore_defaults()
        .isolate_process_tree(false)
}

#[cfg(unix)]
fn reported_process_group(output: &neotales_exec::Output) -> i32 {
    assert!(output.is_ok());
    output
        .text()
        .lines()
        .find_map(|line| line.strip_prefix("pgid="))
        .expect("the subprocess must report its process group")
        .parse()
        .unwrap()
}

#[cfg(unix)]
#[test]
fn capture_isolation_ignores_discarded_and_inherited_streams() {
    let probe = || {
        process_group_probe("check-pgid")
            .env(
                "NEOTALES_EXEC_TEST_PGID",
                nix::unistd::getpgrp().to_string(),
            )
            .max_output_bytes(0)
            .fail_on_output_limit(true)
    };
    let explicit_pipes = || probe().stdout(Stdio::piped()).stderr(Stdio::piped());
    for (mode, success) in [
        ("exec", probe().exec().unwrap().is_ok()),
        ("status", explicit_pipes().status().unwrap().success()),
        ("quiet", explicit_pipes().quiet().unwrap().is_ok()),
        ("run", explicit_pipes().run().unwrap().is_ok()),
    ] {
        assert!(success, "{mode} must stay in the parent's process group");
    }
}

#[cfg(unix)]
#[test]
fn capture_isolation_ignores_merged_stderr_and_forwarded_stdout() {
    let parent = nix::unistd::getpgrp().as_raw();
    let merged = process_group_probe("pgid")
        .merge_stderr(true)
        .max_stderr_bytes(0)
        .fail_on_stderr_limit(true)
        .output()
        .unwrap();
    assert_eq!(reported_process_group(&merged), parent, "merged stderr");

    let forwarded = process_group_probe("pgid")
        .max_stdout_bytes(0)
        .fail_on_stdout_limit(true)
        .pipe(current_test("copy").ignore_defaults())
        .output()
        .unwrap();
    assert_eq!(
        reported_process_group(&forwarded),
        parent,
        "forwarded stdout"
    );
}

#[cfg(unix)]
#[test]
fn capture_isolation_includes_active_streams_and_extends_to_all_stages() {
    let parent = nix::unistd::getpgrp().as_raw();
    let aborting_stdout = || {
        process_group_probe("pgid")
            .max_stdout_bytes(1024)
            .fail_on_stdout_limit(true)
    };
    let captured = aborting_stdout().output().unwrap();
    assert_ne!(reported_process_group(&captured), parent);

    let merged = aborting_stdout().merge_stderr(true).exec().unwrap();
    assert_ne!(reported_process_group(&merged), parent);

    // Even an explicit null handle is conservatively treated as potentially piped.
    let opaque = process_group_probe("pgid")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .max_stderr_bytes(0)
        .fail_on_stderr_limit(true)
        .exec()
        .unwrap();
    assert_ne!(reported_process_group(&opaque), parent);

    let downstream_aborts = process_group_probe("pgid")
        .pipe(
            current_test("copy")
                .ignore_defaults()
                .stdout(Stdio::piped())
                .max_stdout_bytes(1024)
                .fail_on_stdout_limit(true),
        )
        .exec()
        .unwrap();
    assert_ne!(reported_process_group(&downstream_aborts), parent);
}

#[test]
fn stream_limits_and_policies_override_the_fallback_independently() {
    let command = || {
        shell(
            "printf abc; printf def >&2",
            "<nul set /p \"=abc\"& <nul set /p \"=def\" 1>&2& exit /b 0",
        )
    };
    let out = command()
        .max_stdout_bytes(2)
        .fail_on_stdout_limit(false)
        .max_output_bytes(3)
        .fail_on_output_limit(true)
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"ab");
    assert_eq!(out.stderr, b"def");
    assert!(out.stdout_truncated && !out.stderr_truncated);

    let err = command()
        .max_stderr_bytes(1)
        .fail_on_stderr_limit(true)
        .output()
        .unwrap_err();
    assert!(matches!(
        err,
        Error::OutputTooLarge {
            stream: OutputStream::Stderr,
            limit: 1,
            ..
        }
    ));
    let out = write("input")
        .pipe(command().max_stdout_bytes(0).fail_on_stdout_limit(true))
        .max_output_bytes(2)
        .fail_on_output_limit(false)
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"ab");
    assert_eq!(out.stderr, b"de");
    assert!(out.stdout_truncated && out.stderr_truncated);
}

#[test]
fn merged_pipe_timeout_terminates_a_descendant_after_leader_exit() {
    let path =
        std::env::temp_dir().join(format!("neotales-exec-merged-lock-{}", std::process::id()));
    let mut lock = fs::OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let start = Instant::now();
    let result = current_test("locked-tree")
        .env("NEOTALES_EXEC_TEST_LOCK", &path)
        .merge_stderr(true)
        .timeout(Duration::from_millis(500))
        .output();
    let elapsed = start.elapsed();
    // The descendant takes the lock before sleeping; kernel release proves it stopped
    // rather than merely losing its capture pipe. Allow for asynchronous termination.
    let until = Instant::now() + Duration::from_secs(1);
    let locked = loop {
        match lock.try_lock() {
            Err(fs::TryLockError::WouldBlock) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(10));
            }
            result => break result,
        }
    };
    let mut ready = String::new();
    if locked.is_ok() {
        lock.read_to_string(&mut ready).unwrap();
    }
    drop(lock);
    fs::remove_file(path).unwrap();
    locked.unwrap();
    assert_eq!(ready, "ready", "the descendant never acquired the lock");
    assert!(matches!(result, Err(Error::TimedOut { .. })), "{result:?}");
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
}

#[test]
fn abort_identifies_the_stream_and_stops_descendants() {
    let start = Instant::now();
    let err = current_test("overflow-tree")
        .max_output_bytes(1024)
        .fail_on_output_limit(true)
        .output()
        .unwrap_err();
    assert!(
        matches!(
            err,
            Error::OutputTooLarge {
                stream: OutputStream::Stdout,
                limit: 1024,
                ..
            }
        ),
        "unexpected error: {err:?}"
    );
    assert!(start.elapsed() < Duration::from_secs(3));

    let err = shell("printf abc >&2", "<nul set /p \"=abc\" 1>&2& exit /b 0")
        .max_output_bytes(2)
        .fail_on_output_limit(true)
        .output()
        .unwrap_err();
    assert!(
        matches!(
            err,
            Error::OutputTooLarge {
                stream: OutputStream::Stderr,
                limit: 2,
                ..
            }
        ),
        "unexpected error: {err:?}"
    );
}

#[test]
fn timeout_applies_to_process_tree_drain_status_and_quiet() {
    let start = Instant::now();
    let err = current_test("tree")
        .timeout(Duration::from_millis(250))
        .output()
        .unwrap_err();
    assert!(matches!(err, Error::TimedOut { .. }));
    for result in [
        current_test("sleep")
            .timeout(Duration::from_millis(250))
            .quiet()
            .map(|_| ()),
        current_test("sleep")
            .timeout(Duration::from_millis(250))
            .status()
            .map(|_| ()),
    ] {
        assert!(matches!(result, Err(Error::TimedOut { .. })));
    }
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn deadlines_include_hooks_and_accept_duration_max() {
    let mut command = write("never");
    let _hook = command.add_logger(|_| std::thread::sleep(Duration::from_millis(100)));
    let err = write("first")
        .pipe(command)
        .timeout(Duration::from_millis(50))
        .output()
        .unwrap_err();
    assert!(matches!(err, Error::TimedOut { .. }));
    assert_eq!(
        write("ok").timeout(Duration::MAX).output().unwrap().stdout,
        b"ok"
    );
}

#[test]
fn partial_spawn_and_hook_unwind_leave_no_reader_hanging() {
    let start = Instant::now();
    let result = current_test("tree")
        .isolate_process_tree(true)
        .pipe(Command::new("neotales-no-such-executable-3025"))
        .output();
    assert!(matches!(result, Err(Error::Spawn { .. })));
    assert!(start.elapsed() < Duration::from_secs(3));

    let result = std::panic::catch_unwind(|| {
        let mut next = write("never");
        let _hook = next.add_logger(|_| panic!("test hook panics"));
        let _ = current_test("tree")
            .isolate_process_tree(true)
            .pipe(next)
            .output();
    });
    assert!(result.is_err());
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn malformed_later_stages_never_fire_earlier_hooks() {
    let calls = Arc::new(AtomicUsize::new(0));
    for (invalid, expected) in [
        (Command::new("bad\0program"), "program"),
        (write("x").arg("arg\0"), "argument"),
        (write("x").env("", "value"), "environment key"),
        (write("x").env("a=b", "value"), "environment key"),
        (write("x").env("a", "value\0"), "environment value"),
        (write("x").current_dir("path\0"), "working directory"),
    ] {
        let seen = Arc::clone(&calls);
        let mut first = write("never");
        let _hook = first.add_logger(move |_| {
            seen.fetch_add(1, Ordering::Relaxed);
        });
        assert!(
            matches!(first.pipe(invalid).output(), Err(Error::InvalidInput { field }) if field == expected)
        );
    }
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[test]
fn default_debug_and_display_redact_args_environment_paths_and_bytes() {
    let canary = "CONFIDENTIAL471";
    let mut command = shell(
        "printf CONFIDENTIAL471 >&2; exit 3",
        "<nul set /p \"=CONFIDENTIAL471\" 1>&2& exit /b 3",
    )
    .env("PROBE", canary);
    let _hook = command.add_logger(move |view| {
        assert!(
            view.args
                .iter()
                .any(|arg| arg.to_string_lossy().contains(canary))
        );
        assert!(!format!("{view:?}").contains(canary));
    });
    for text in [
        format!("{command:?}"),
        format!("{:?}", command.get_args()),
        format!("{:?}", command.get_envs()),
    ] {
        assert!(!text.contains(canary));
    }
    let out = command.output().unwrap();
    let error = out.to_error().unwrap_err();
    assert_eq!(out.error_lines(), [canary]);
    for text in [
        format!("{out:?}"),
        format!("{:?}", out.last_stage()),
        format!("{error:?}"),
        error.to_string(),
    ] {
        assert!(!text.contains(canary));
    }
    let error = Command::new(canary).spawn().unwrap_err();
    assert!(!format!("{error:?} {error}").contains(canary));
}

#[test]
fn logger_detach_drops_callbacks_outside_the_registry_lock() {
    struct ReentrantDrop;
    impl Drop for ReentrantDrop {
        fn drop(&mut self) {
            add_logger(|_| ()).detach();
        }
    }
    let count = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&count);
    let on_drop = ReentrantDrop;
    let handle = add_logger(move |view: &CommandView| {
        let _ = &on_drop;
        if view
            .args
            .iter()
            .any(|arg| arg.to_string_lossy().contains("loggingProbe"))
        {
            seen.fetch_add(1, Ordering::Relaxed);
        }
    });
    write("loggingProbe")
        .isolate_process_tree(true)
        .output()
        .unwrap();
    assert!(handle.is_attached());
    handle.detach();
    handle.detach();
    write("loggingProbe").output().unwrap();
    assert!(!handle.is_attached());
    assert_eq!(count.load(Ordering::Relaxed), 1);
}

#[test]
fn owned_temp_cleanup_never_recursively_removes_unrelated_files() {
    let dir = std::env::temp_dir().join(format!("neotales-exec-ownership-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let owned = dir.join("owned");
    let unrelated = dir.join("unrelated");
    fs::write(&owned, b"script").unwrap();
    fs::write(&unrelated, b"caller data").unwrap();
    write("ok")
        .with_temp_file(unrelated.clone())
        .status()
        .unwrap();
    assert_eq!(fs::read(&unrelated).unwrap(), b"caller data");
    let result = write("ok").with_owned_temp_file(&owned, &dir).output();
    assert!(matches!(result, Err(Error::TempCleanup { .. })));
    assert!(!owned.exists());
    assert_eq!(fs::read(&unrelated).unwrap(), b"caller data");
    fs::remove_file(unrelated).unwrap();
    fs::remove_dir(dir).unwrap();
}
