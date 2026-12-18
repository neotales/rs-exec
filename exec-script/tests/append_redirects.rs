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

#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    let Ok(output) = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output()
    else {
        return false;
    };
    String::from_utf8_lossy(&output.stdout).contains(&pid.to_string())
}

/// Whether a real `echo` executable is available. On Windows its absence
/// is a hard failure: the lane must provide the MSYS2/C-runtime echo that
/// rejects append-only handles, or the original EBADF stays hidden.
fn require_echo() -> bool {
    if which("echo").is_some() {
        return true;
    }
    #[cfg(windows)]
    panic!("Windows append regression requires a real echo executable on PATH");
    #[cfg(not(windows))]
    return false;
}

/// Child fixture invoked as `"$CHILD" --ignored --exact append_fixture
/// --nocapture` with payloads driven by `APPEND_FIXTURE_*` variables:
/// `{PREFIX}-{index:06}\n` lines on stdout/stderr, an optional ready/go
/// barrier, an optional sleep after flushing, and an exit code.
#[test]
#[ignore = "child fixture for append redirection tests"]
// The leader intentionally drops the grandchild it spawns: no valid
// `wait` exists from a process that is about to exit.
#[allow(clippy::zombie_processes)]
fn append_fixture() {
    use std::io::Write as _;

    fn var(name: &str) -> String {
        std::env::var(name).unwrap_or_default()
    }
    fn count(name: &str) -> usize {
        var(name).parse().unwrap_or(0)
    }

    // Grandchild role: hold inherited stdout/stderr open while sleeping so
    // the parent's pipe cannot reach EOF until this process ends.
    if var("APPEND_FIXTURE_ROLE") == "grandchild" {
        if let Ok(pid_path) = std::env::var("APPEND_FIXTURE_PID_PATH") {
            let _ = fs::write(pid_path, std::process::id().to_string());
        }
        let sleep_ms: u64 = var("APPEND_FIXTURE_SLEEP_MS").parse().unwrap_or(0);
        std::thread::sleep(Duration::from_millis(sleep_ms));
        std::process::exit(0);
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

    // Spawn a grandchild that inherits stdout/stderr and sleeps, so the
    // leader can exit while the pipes stay open. The Child handle is
    // dropped (detached): only the supervisor's tree kill can end it.
    if var("APPEND_FIXTURE_SPAWN_GRANDCHILD") == "1" {
        let mut grandchild = std::process::Command::new(
            std::env::current_exe().expect("current exe for grandchild"),
        );
        grandchild
            .args(["--ignored", "--exact", "append_fixture", "--nocapture"])
            .env_clear()
            .env("APPEND_FIXTURE_ROLE", "grandchild")
            .env(
                "APPEND_FIXTURE_SLEEP_MS",
                var("APPEND_FIXTURE_GRANDCHILD_SLEEP_MS"),
            )
            .env("APPEND_FIXTURE_PID_PATH", var("APPEND_FIXTURE_PID_PATH"));
        let _ = grandchild.spawn().expect("spawn grandchild fixture");
    }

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
    if !require_echo() {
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
    // sinks are deterministically opened before either payload flows: an
    // implementation that positions both sinks at the same initial EOF
    // would let the second payload overwrite the first, shrinking the
    // file. Payloads go to stderr, which carries no libtest banner, so
    // the shared file's first writer bytes are the payloads themselves.
    // Assertions validate uniquely framed records and exact total bytes
    // without assuming the two writers' blocks stay contiguous or in
    // any particular order relative to each other.
    let mut handles = Vec::new();
    for name in ["alpha", "beta"] {
        let dir0 = dir.0.clone();
        let ready = dir.path(&format!("ready-{name}.marker"));
        let go = dir.path("go.marker");
        handles.push(std::thread::spawn(move || {
            let runner = Runner::new()
                .env_clear()
                .env("CHILD", std::env::current_exe().unwrap().to_str().unwrap())
                .env("APPEND_FIXTURE_STDERR_PREFIX", name)
                .env("APPEND_FIXTURE_STDERR_COUNT", "3")
                .env("APPEND_FIXTURE_READY", ready.to_str().unwrap())
                .env("APPEND_FIXTURE_GO", go.to_str().unwrap())
                .current_dir(&dir0);
            runner
                .output(r#""$CHILD" --ignored --exact append_fixture --nocapture 2>> shared.log"#)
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
    for payload in [&payload_alpha, &payload_beta] {
        let mut previous_at = 0;
        for line in payload.lines() {
            let record = format!("{line}\n");
            let at = on_disk
                .find(&record)
                .unwrap_or_else(|| panic!("record {record:?} missing from {on_disk:?}"));
            assert_eq!(
                on_disk.matches(&record).count(),
                1,
                "record {record:?} duplicated or overwritten in {on_disk:?}"
            );
            assert!(
                at >= previous_at,
                "per-writer record order changed in {on_disk:?}"
            );
            previous_at = at;
        }
    }
    assert_eq!(
        on_disk.len(),
        "seed\n".len() + payload_alpha.len() + payload_beta.len(),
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

    // Sink workers are joined before the timeout return: the payload the
    // child flushed before sleeping is complete in the append file
    // immediately, with nothing landing after the return.
    let expected = format!("seed\n{HARNESS_BANNER}{}", expected_payload("out", 1));
    assert_eq!(fs::read_to_string(dir.path("out.log")).unwrap(), expected);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        fs::read_to_string(dir.path("out.log")).unwrap(),
        expected,
        "appended bytes landed after the deadline return"
    );
}

// Windows-only: supervised sink pipes make the deadline apply through
// EOF. On Unix the child inherits the append file directly, so leader
// exit completes the command while a descendant legitimately keeps the
// inherited fd open — the pre-existing shell-like contract.
#[cfg(windows)]
#[test]
fn append_descendant_holding_pipe_times_out_at_deadline() {
    let _guard = serial();
    let previous = set_defaults(CommandDefaults::new().timeout(Duration::from_millis(1000)));
    let _defaults = RestoreDefaults(previous);

    let dir = Scratch::new();
    fs::write(dir.path("out.log"), b"seed-out\n").unwrap();
    fs::write(dir.path("err.log"), b"seed-err\n").unwrap();
    let pid_path = dir.path("grandchild.pid");
    let started = Instant::now();
    // The leader writes both payloads, spawns a grandchild inheriting
    // both pipes, and exits successfully. EOF is held by the grandchild
    // alone, so the deadline — not leader exit — must end the run, and
    // the tree kill must reclaim the grandchild.
    let result = fixture_runner(&dir)
        .env("APPEND_FIXTURE_PREFIX", "out")
        .env("APPEND_FIXTURE_COUNT", "1")
        .env("APPEND_FIXTURE_STDERR_PREFIX", "err")
        .env("APPEND_FIXTURE_STDERR_COUNT", "1")
        .env("APPEND_FIXTURE_SPAWN_GRANDCHILD", "1")
        .env("APPEND_FIXTURE_GRANDCHILD_SLEEP_MS", "10000")
        .env("APPEND_FIXTURE_PID_PATH", pid_path.to_str().unwrap())
        .output(r#""$CHILD" --ignored --exact append_fixture --nocapture >> out.log 2>> err.log"#);
    let elapsed = started.elapsed();

    assert!(
        matches!(result, Err(Error::Exec(ExecError::TimedOut { .. }))),
        "expected deadline through descendant-held EOF, got {result:?} after {elapsed:?}"
    );
    assert!(elapsed < Duration::from_secs(5), "blocked for {elapsed:?}");

    // Leader banner + payload, then the grandchild's own libtest banner
    // (it is the same fixture binary) into the inherited pipe.
    let expected_out = format!(
        "seed-out\n{HARNESS_BANNER}{}{HARNESS_BANNER}",
        expected_payload("out", 1)
    );
    let expected_err = format!("seed-err\n{}", expected_payload("err", 1));
    assert_eq!(
        fs::read_to_string(dir.path("out.log")).unwrap(),
        expected_out,
        "stdout payload must be complete at return"
    );
    assert_eq!(
        fs::read_to_string(dir.path("err.log")).unwrap(),
        expected_err,
        "stderr payload must be complete at return"
    );

    // No post-return writes: both files must stay byte-identical.
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        fs::read_to_string(dir.path("out.log")).unwrap(),
        expected_out
    );
    assert_eq!(
        fs::read_to_string(dir.path("err.log")).unwrap(),
        expected_err
    );

    // The grandchild was reclaimed by the tree kill, not left sleeping.
    let pid_text = fs::read_to_string(&pid_path).expect("grandchild pid file");
    let pid: u32 = pid_text.trim().parse().expect("grandchild pid");
    let deadline = Instant::now() + Duration::from_secs(3);
    while pid_alive(pid) {
        assert!(Instant::now() < deadline, "grandchild {pid} leaked");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn append_failed_spawn_in_pipeline_leaves_no_post_return_writes() {
    let _guard = serial();
    let dir = Scratch::new();
    fs::write(dir.path("out.log"), b"seed\n").unwrap();

    // Deterministic controlled worker: a copy of this test binary under a
    // static program name (so the pipeline takes the external fast path),
    // whose fixture signals readiness and then waits for a go marker this
    // test never creates before the assertions. Stage 2 fails to spawn
    // while stage 1 is parked at the barrier, so no payload byte can be
    // written before the failure — regardless of spawn/write ordering.
    // (The libtest banner may or may not have been emitted before the
    // stage-1 kill lands, so the only bytes allowed after the seed are a
    // possibly-empty prefix of it.)
    let fixture_exe = dir.path(&format!("append-fixture{}", std::env::consts::EXE_SUFFIX));
    fs::copy(std::env::current_exe().expect("current exe"), &fixture_exe)
        .expect("copy fixture binary");
    let result = Runner::new()
        .env_clear()
        .env("PATH", dir.0.to_str().unwrap())
        .env("APPEND_FIXTURE_PREFIX", "out")
        .env("APPEND_FIXTURE_COUNT", "1")
        .env(
            "APPEND_FIXTURE_READY",
            dir.path("ready.marker").to_str().unwrap(),
        )
        .env("APPEND_FIXTURE_GO", dir.path("go.marker").to_str().unwrap())
        .current_dir(&dir.0)
        .output(
            "append-fixture --ignored --exact append_fixture --nocapture >> out.log \
             | vrun-append-missing-child-xyz",
        );
    assert!(
        matches!(result, Err(Error::Exec(ExecError::Spawn { .. }))),
        "expected spawn error, got {result:?}"
    );
    let settled = fs::read_to_string(dir.path("out.log")).unwrap();
    assert!(
        settled.starts_with("seed\n"),
        "seed must be preserved verbatim, got {settled:?}"
    );
    let remainder = &settled["seed\n".len()..];
    assert!(
        HARNESS_BANNER.starts_with(remainder),
        "only a possible banner prefix may follow the seed, got {settled:?}"
    );
    assert!(
        !settled.contains("out-000000"),
        "barrier payload must never be written, got {settled:?}"
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        fs::read_to_string(dir.path("out.log")).unwrap(),
        settled,
        "bytes landed after the failed pipeline returned"
    );

    // Cleanup: release any surviving fixture so it can exit; scratch
    // removal above already captured every assertion that matters.
    let _ = fs::write(dir.path("go.marker"), b"go");
    std::thread::sleep(Duration::from_millis(150));
}

#[test]
fn append_overridden_redirects_only_final_receives_payload() {
    use std::fmt::Write as _;

    let _guard = serial();
    let dir = Scratch::new();
    let mut script = String::from(r#""$CHILD" --ignored --exact append_fixture --nocapture"#);
    for index in 0..12 {
        let _ = write!(script, " >> r{index}.log");
    }
    let result = fixture_runner(&dir)
        .env("APPEND_FIXTURE_PREFIX", "out")
        .env("APPEND_FIXTURE_COUNT", "1")
        .output(&script)
        .expect("run");
    assert!(result.is_ok(), "stderr: {}", result.error_text());
    // Every target is opened in source order (created), but only the
    // final effective stdout route may receive payload — and only it
    // may occupy a supervised worker.
    for index in 0..11 {
        assert_eq!(
            fs::read_to_string(dir.path(&format!("r{index}.log"))).unwrap(),
            "",
            "overridden redirect r{index}.log received payload"
        );
    }
    assert_eq!(
        fs::read_to_string(dir.path("r11.log")).unwrap(),
        format!("{HARNESS_BANNER}{}", expected_payload("out", 1))
    );
}

#[test]
fn append_simultaneous_large_stdout_and_stderr() {
    let _guard = serial();
    let dir = Scratch::new();
    fs::write(dir.path("large-out.log"), b"seed-out\n").unwrap();
    fs::write(dir.path("large-err.log"), b"seed-err\n").unwrap();
    let result = fixture_runner(&dir)
        .env("APPEND_FIXTURE_PREFIX", "row")
        .env("APPEND_FIXTURE_COUNT", "20000")
        .env("APPEND_FIXTURE_STDERR_PREFIX", "erow")
        .env("APPEND_FIXTURE_STDERR_COUNT", "20000")
        .output(
            r#""$CHILD" --ignored --exact append_fixture --nocapture >> large-out.log 2>> large-err.log"#,
        )
        .expect("run");
    assert!(result.is_ok(), "stderr: {}", result.error_text());
    assert_eq!(
        fs::read_to_string(dir.path("large-out.log")).unwrap(),
        format!(
            "seed-out\n{HARNESS_BANNER}{}",
            expected_payload("row", 20000)
        )
    );
    assert_eq!(
        fs::read_to_string(dir.path("large-err.log")).unwrap(),
        format!("seed-err\n{}", expected_payload("erow", 20000))
    );
}

/// Locates the actual Git for Windows `usr/bin/echo.exe` by stable
/// installation discovery: the standard per-machine (`Program Files`,
/// `Program Files (x86)`) and per-user (`%LOCALAPPDATA%\Programs\Git`)
/// install roots, then an `echo` already on `PATH`. Fails loudly when
/// none exists — this lane must provision Git for Windows, not skip.
#[cfg(windows)]
fn discover_git_for_windows_echo() -> PathBuf {
    let mut candidates: Vec<PathBuf> = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Ok(root) = std::env::var(var) {
            candidates.push(PathBuf::from(root).join(r"Git\usr\bin\echo.exe"));
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local).join(r"Programs\Git\usr\bin\echo.exe"));
    }
    if let Some(on_path) = which("echo") {
        candidates.push(on_path);
    }
    candidates
        .into_iter()
        .find(|candidate| candidate.is_file())
        .expect(
            "Git for Windows usr/bin/echo.exe not found in stable install locations \
             (Program Files/Git, Program Files (x86)/Git, %LOCALAPPDATA%/Programs/Git) \
             or on PATH; the Windows append lane must provision Git for Windows",
        )
}

/// The original Windows repro, proven with one binary: the MSYS2 echo
/// that rejects a directly inherited append-only handle (EBADF, the
/// pre-fix routing) must succeed through the runner's supervised sink
/// routing. The control half fails loudly if the discovered binary is
/// not the rejecting kind, so this test cannot pass vacuously.
#[cfg(windows)]
#[test]
fn windows_msys_echo_rejects_direct_append_handle_but_succeeds_via_runner() {
    let _guard = serial();
    let echo = discover_git_for_windows_echo();
    let dir = Scratch::new();

    // Control: hand the echo process an append-only file handle directly,
    // as pre-fix routing did. It must fail EBADF and leave the seed.
    let control_path = dir.path("control.log");
    fs::write(&control_path, b"seed\n").unwrap();
    let control_file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&control_path)
        .expect("open append-only control file");
    let control = std::process::Command::new(&echo)
        .arg("control")
        .stdout(control_file)
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("run control echo");
    let control_stderr = String::from_utf8_lossy(&control.stderr);
    assert!(
        !control.status.success(),
        "control echo unexpectedly accepted an append-only handle \
         (is {} really the MSYS2/C-runtime echo?): status {:?}, stderr {control_stderr:?}",
        echo.display(),
        control.status
    );
    assert!(
        control_stderr.contains("Bad file descriptor"),
        "expected EBADF evidence from control echo, got stderr {control_stderr:?} \
         (is {} really the MSYS2/C-runtime echo?)",
        echo.display()
    );
    assert_eq!(
        fs::read_to_string(&control_path).unwrap(),
        "seed\n",
        "control append must not write or truncate"
    );

    // Fixed path: the same binary through the runner (supervised sink).
    fs::write(dir.path("app.log"), b"seed\n").unwrap();
    let echo_text = echo.to_str().expect("echo path is UTF-8");
    let result = Runner::new()
        .current_dir(&dir.0)
        .env("ECHO_BIN", echo_text)
        .fail_fast(true)
        .output("\"$ECHO_BIN\" forced >> forced.log\n\"$ECHO_BIN\" second >> app.log")
        .expect("run fixed echo appends");
    assert!(result.is_ok(), "stderr: {}", result.error_text());
    assert_eq!(read_normalized(&dir, "forced.log"), "forced\n");
    assert_eq!(read_normalized(&dir, "app.log"), "seed\nsecond\n");
}
