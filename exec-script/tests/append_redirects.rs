//! Append-redirection regression tests covering the Windows EBADF shapes.
//!
//! On Windows an append target is opened append-only in the parent and an
//! external child receives a pipe that the parent drains into that handle
//! (see `runner.rs`). These tests also run on Unix, where the child
//! inherits the `O_APPEND` file directly, and assert the same observable
//! contract: seeds are preserved, payloads accumulate at EOF, and distinct
//! independently opened append sinks never overwrite each other.
//!
//! The fixture child is this test binary run under libtest. With
//! `--nocapture`, libtest writes [`HARNESS_BANNER`] to the child's stdout
//! before the fixture body runs; the fixture then calls
//! `std::process::exit`, so no libtest result lines follow the payload.
//! Assertions include the banner exactly where stdout is redirected.

use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use neotales_exec::{CommandDefaults, Error as ExecError, reset_defaults, set_defaults, which};
use neotales_exec_script::{Error, Runner};

const HARNESS_BANNER: &str = "\nrunning 1 test\n";

/// Serializes the tests in this file: the deadline test installs global
/// `neotales-exec` defaults, which must not leak into a concurrent test.
static SERIAL: Mutex<()> = Mutex::new(());

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "vrun-append-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct RestoreDefaults(CommandDefaults);

impl Drop for RestoreDefaults {
    fn drop(&mut self) {
        set_defaults(self.0);
        reset_defaults();
    }
}

fn expected_payload(prefix: &str, count: usize) -> String {
    use std::fmt::Write as _;

    let mut payload = String::new();
    for index in 0..count {
        let _ = writeln!(payload, "{prefix}-{index:06}");
    }
    payload
}

fn fixture_runner(dir: &Scratch) -> Runner {
    Runner::new()
        .env_clear()
        .env("CHILD", std::env::current_exe().unwrap().to_str().unwrap())
        .current_dir(&dir.0)
}

fn read_normalized(dir: &Scratch, name: &str) -> String {
    fs::read_to_string(dir.path(name))
        .unwrap()
        .replace("\r\n", "\n")
}

/// Child fixture invoked as `"$CHILD" --ignored --exact append_fixture
/// --nocapture` with payloads driven by `APPEND_FIXTURE_*` variables:
/// `{PREFIX}-{index:06}\n` lines on stdout/stderr, an optional ready/go
/// barrier, an optional sleep after flushing, and an exit code.
#[test]
#[ignore = "child fixture for append redirection tests"]
fn append_fixture() {
    use std::io::Write as _;

    fn var(name: &str) -> String {
        std::env::var(name).unwrap_or_default()
    }
    fn count(name: &str) -> usize {
        var(name).parse().unwrap_or(0)
    }

    if let Ok(ready) = std::env::var("APPEND_FIXTURE_READY") {
        fs::write(&ready, b"ready").expect("write ready marker");
        let go = std::env::var("APPEND_FIXTURE_GO").expect("go marker path");
        let deadline = Instant::now() + Duration::from_secs(30);
        while !PathBuf::from(&go).exists() {
            assert!(Instant::now() < deadline, "timed out waiting for go marker");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    let stdout = std::io::stdout();
    let mut stdout = stdout.lock();
    stdout
        .write_all(
            expected_payload(&var("APPEND_FIXTURE_PREFIX"), count("APPEND_FIXTURE_COUNT"))
                .as_bytes(),
        )
        .expect("write fixture stdout");
    stdout.flush().expect("flush fixture stdout");
    drop(stdout);

    let stderr = std::io::stderr();
    let mut stderr = stderr.lock();
    stderr
        .write_all(
            expected_payload(
                &var("APPEND_FIXTURE_STDERR_PREFIX"),
                count("APPEND_FIXTURE_STDERR_COUNT"),
            )
            .as_bytes(),
        )
        .expect("write fixture stderr");
    stderr.flush().expect("flush fixture stderr");
    drop(stderr);

    let sleep_ms: u64 = var("APPEND_FIXTURE_SLEEP_MS").parse().unwrap_or(0);
    if sleep_ms > 0 {
        std::thread::sleep(Duration::from_millis(sleep_ms));
    }
    let code: i32 = var("APPEND_FIXTURE_EXIT").parse().unwrap_or(0);
    std::process::exit(code);
}

#[test]
fn external_echo_append_shapes() {
    let _guard = serial();
    if which("echo").is_none() {
        return;
    }
    let dir = Scratch::new();
    fs::write(dir.path("app.log"), b"seed\n").unwrap();
    fs::write(dir.path("over_existing.log"), b"old\nolder\n").unwrap();
    let result = Runner::new()
        .current_dir(&dir.0)
        .fail_fast(true)
        .output(
            "echo overwritten > over.log\n\
             echo overwritten > over_existing.log\n\
             echo forced >> forced.log\n\
             echo second >> app.log\n\
             echo pre > order.log\n\
             echo post >> order.log\n\
             echo consumed >> order.log",
        )
        .expect("run");
    assert!(result.is_ok(), "stderr: {}", result.error_text());
    assert_eq!(read_normalized(&dir, "over.log"), "overwritten\n");
    assert_eq!(
        read_normalized(&dir, "over_existing.log"),
        "overwritten\n",
        "overwrite-existing truncates"
    );
    assert_eq!(
        read_normalized(&dir, "forced.log"),
        "forced\n",
        "append-new"
    );
    assert_eq!(
        read_normalized(&dir, "app.log"),
        "seed\nsecond\n",
        "append-existing preserves the seed"
    );
    assert_eq!(
        read_normalized(&dir, "order.log"),
        "pre\npost\nconsumed\n",
        "overwrite then repeated appends"
    );
}

#[test]
fn append_stdout_and_stderr_preserve_seeds() {
    let _guard = serial();
    let dir = Scratch::new();
    fs::write(dir.path("out.log"), b"seed-out\n").unwrap();
    fs::write(dir.path("err.log"), b"seed-err\n").unwrap();
    let result = fixture_runner(&dir)
        .env("APPEND_FIXTURE_PREFIX", "out")
        .env("APPEND_FIXTURE_COUNT", "2")
        .env("APPEND_FIXTURE_STDERR_PREFIX", "err")
        .env("APPEND_FIXTURE_STDERR_COUNT", "2")
        .output(r#""$CHILD" --ignored --exact append_fixture --nocapture >> out.log 2>> err.log"#)
        .expect("run");
    assert!(result.is_ok(), "stderr: {}", result.error_text());
    assert_eq!(
        fs::read_to_string(dir.path("out.log")).unwrap(),
        format!("seed-out\n{HARNESS_BANNER}{}", expected_payload("out", 2))
    );
    assert_eq!(
        fs::read_to_string(dir.path("err.log")).unwrap(),
        format!("seed-err\n{}", expected_payload("err", 2))
    );
}

#[test]
fn append_large_stdout_streams_to_eof() {
    let _guard = serial();
    let dir = Scratch::new();
    fs::write(dir.path("large.log"), b"seed\n").unwrap();
    // ~640KiB: far beyond any pipe buffer, so the run only completes if
    // the parent drains the child's pipe concurrently with execution.
    let result = fixture_runner(&dir)
        .env("APPEND_FIXTURE_PREFIX", "row")
        .env("APPEND_FIXTURE_COUNT", "40000")
        .output(r#""$CHILD" --ignored --exact append_fixture --nocapture >> large.log"#)
        .expect("run");
    assert!(result.is_ok(), "stderr: {}", result.error_text());
    assert_eq!(
        fs::read_to_string(dir.path("large.log")).unwrap(),
        format!("seed\n{HARNESS_BANNER}{}", expected_payload("row", 40000))
    );
}

#[test]
fn overwrite_redirect_still_truncates() {
    let _guard = serial();
    let dir = Scratch::new();
    fs::write(
        dir.path("over.log"),
        b"old-content-that-must-go\n".repeat(4),
    )
    .unwrap();
    let result = fixture_runner(&dir)
        .env("APPEND_FIXTURE_PREFIX", "new")
        .env("APPEND_FIXTURE_COUNT", "1")
        .output(r#""$CHILD" --ignored --exact append_fixture --nocapture > over.log"#)
        .expect("run");
    assert!(result.is_ok(), "stderr: {}", result.error_text());
    assert_eq!(
        fs::read_to_string(dir.path("over.log")).unwrap(),
        format!("{HARNESS_BANNER}{}", expected_payload("new", 1))
    );
}

#[test]
fn append_child_nonzero_exit_still_delivers_payloads() {
    let _guard = serial();
    let dir = Scratch::new();
    fs::write(dir.path("out.log"), b"seed\n").unwrap();
    let result = fixture_runner(&dir)
        .env("APPEND_FIXTURE_PREFIX", "out")
        .env("APPEND_FIXTURE_COUNT", "1")
        .env("APPEND_FIXTURE_STDERR_PREFIX", "err")
        .env("APPEND_FIXTURE_STDERR_COUNT", "1")
        .env("APPEND_FIXTURE_EXIT", "3")
        .output(r#""$CHILD" --ignored --exact append_fixture --nocapture >> out.log 2>> err.log"#)
        .expect("run");
    assert_eq!(result.code, 3);
    assert_eq!(
        fs::read_to_string(dir.path("out.log")).unwrap(),
        format!("seed\n{HARNESS_BANNER}{}", expected_payload("out", 1))
    );
    assert_eq!(
        fs::read_to_string(dir.path("err.log")).unwrap(),
        expected_payload("err", 1)
    );
}

#[test]
fn append_missing_child_errors_and_preserves_seed() {
    let _guard = serial();
    let dir = Scratch::new();
    fs::write(dir.path("out.log"), b"seed\n").unwrap();
    let result = fixture_runner(&dir).output("vrun-append-missing-child-xyz >> out.log");
    assert!(
        matches!(result, Err(Error::Exec(ExecError::Spawn { .. }))),
        "expected spawn error, got {result:?}"
    );
    assert_eq!(fs::read_to_string(dir.path("out.log")).unwrap(), "seed\n");
}

#[test]
fn append_to_missing_directory_errors_without_running_child() {
    let _guard = serial();
    let dir = Scratch::new();
    let ready = dir.path("ready.marker");
    let result = fixture_runner(&dir)
        .env("APPEND_FIXTURE_READY", ready.to_str().unwrap())
        .env("APPEND_FIXTURE_GO", dir.path("go.marker").to_str().unwrap())
        .env("APPEND_FIXTURE_PREFIX", "out")
        .env("APPEND_FIXTURE_COUNT", "1")
        .output(r#""$CHILD" --ignored --exact append_fixture --nocapture >> missing-dir/out.log"#);
    assert!(
        matches!(result, Err(Error::Io { .. })),
        "expected I/O error, got {result:?}"
    );
    assert!(
        !ready.exists(),
        "child must not run when the sink cannot open"
    );
    assert!(!dir.path("missing-dir").exists());
}

#[test]
fn append_independent_writers_both_survive() {
    let _guard = serial();
    let dir = Scratch::new();
    fs::write(dir.path("shared.log"), b"seed\n").unwrap();

    // Each writer's child signals readiness (its append sink has been
    // opened by its runner) and only writes after the go marker, so both
    // sinks are deterministically opened before either payload flows.
    let mut handles = Vec::new();
    for name in ["alpha", "beta"] {
        let dir0 = dir.0.clone();
        let ready = dir.path(&format!("ready-{name}.marker"));
        let go = dir.path("go.marker");
        handles.push(std::thread::spawn(move || {
            let runner = Runner::new()
                .env_clear()
                .env("CHILD", std::env::current_exe().unwrap().to_str().unwrap())
                .env("APPEND_FIXTURE_PREFIX", name)
                .env("APPEND_FIXTURE_COUNT", "3")
                .env("APPEND_FIXTURE_READY", ready.to_str().unwrap())
                .env("APPEND_FIXTURE_GO", go.to_str().unwrap())
                .current_dir(&dir0);
            runner
                .output(r#""$CHILD" --ignored --exact append_fixture --nocapture >> shared.log"#)
                .expect("writer run")
        }));
    }

    let deadline = Instant::now() + Duration::from_secs(10);
    for name in ["alpha", "beta"] {
        let ready = dir.path(&format!("ready-{name}.marker"));
        while !ready.exists() {
            assert!(
                Instant::now() < deadline,
                "writer {name} never signalled readiness"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fs::write(dir.path("go.marker"), b"go").unwrap();

    for handle in handles {
        let result = handle.join().expect("writer thread panicked");
        assert!(result.is_ok(), "stderr: {}", result.error_text());
    }

    let on_disk = fs::read_to_string(dir.path("shared.log")).unwrap();
    let payload_alpha = expected_payload("alpha", 3);
    let payload_beta = expected_payload("beta", 3);
    assert!(on_disk.starts_with("seed\n"), "seed lost: {on_disk:?}");
    assert!(
        on_disk.contains(&payload_alpha),
        "alpha payload missing or interleaved: {on_disk:?}"
    );
    assert!(
        on_disk.contains(&payload_beta),
        "beta payload missing or interleaved: {on_disk:?}"
    );
    assert_eq!(
        on_disk.len(),
        "seed\n".len() + 2 * HARNESS_BANNER.len() + payload_alpha.len() + payload_beta.len(),
        "appended bytes lost or duplicated: {on_disk:?}"
    );
}

#[test]
fn append_deadline_returns_promptly_and_preserves_seed() {
    let _guard = serial();
    let previous = set_defaults(CommandDefaults::new().timeout(Duration::from_millis(1000)));
    let _defaults = RestoreDefaults(previous);

    let dir = Scratch::new();
    fs::write(dir.path("out.log"), b"seed\n").unwrap();
    let started = Instant::now();
    let result = fixture_runner(&dir)
        .env("APPEND_FIXTURE_PREFIX", "out")
        .env("APPEND_FIXTURE_COUNT", "1")
        .env("APPEND_FIXTURE_SLEEP_MS", "30000")
        .output(r#""$CHILD" --ignored --exact append_fixture --nocapture >> out.log"#);
    let elapsed = started.elapsed();

    assert!(
        matches!(result, Err(Error::Exec(ExecError::TimedOut { .. }))),
        "expected timeout, got {result:?}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "deadline path blocked for {elapsed:?}"
    );

    // The drain was detached, not joined: the payload the child flushed
    // before sleeping still lands in the append file once the killed
    // child's pipe closes. Poll briefly instead of assuming it is there.
    let expected = format!("seed\n{HARNESS_BANNER}{}", expected_payload("out", 1));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let on_disk = fs::read_to_string(dir.path("out.log")).unwrap();
        if on_disk == expected {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "payload never landed after deadline: {on_disk:?}"
        );
        assert!(
            expected.starts_with(&on_disk) || on_disk.starts_with("seed\n"),
            "seed corrupted while draining: {on_disk:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}
