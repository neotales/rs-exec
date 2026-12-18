//! Supervised output-sink tests for [`Command`] and [`Pipeline`].
//!
//! The fixture child is this test binary run under libtest with
//! `--nocapture`; like the script-level append tests it exits via
//! `std::process::exit`, so its stdout sink receives exactly the libtest
//! banner plus the fixture payload.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use neotales_exec::{Command, Error, MAX_SINK_STREAMS, OutputStream};

const HARNESS_BANNER: &str = "\nrunning 1 test\n";

#[derive(Clone, Default)]
struct VecSink(Arc<Mutex<Vec<u8>>>);

impl VecSink {
    fn bytes(&self) -> Vec<u8> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl io::Write for VecSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Accepts `budget` bytes in total, then fails every further write.
struct FailAfterSink {
    budget: Arc<AtomicUsize>,
}

impl io::Write for FailAfterSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let remaining = self.budget.load(Ordering::SeqCst);
        if remaining == 0 {
            return Err(io::Error::other("injected sink failure"));
        }
        let take = remaining.min(buf.len());
        self.budget.store(remaining - take, Ordering::SeqCst);
        Ok(take)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct PanicSink;

impl io::Write for PanicSink {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        panic!("injected sink panic");
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct FlushFailSink(Arc<Mutex<Vec<u8>>>);

impl io::Write for FlushFailSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::other("injected flush failure"))
    }
}

/// Writes at most three bytes per call; `write_all` must loop.
struct PartialSink(Arc<Mutex<Vec<u8>>>);

impl io::Write for PartialSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let take = buf.len().min(3);
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(&buf[..take]);
        Ok(take)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct BlockedState {
    released: bool,
    written: Vec<u8>,
}

/// Blocks inside `write` until the test releases the gate.
#[derive(Clone)]
struct BlockedSink(Arc<(Mutex<BlockedState>, Condvar)>);

impl BlockedSink {
    fn new() -> Self {
        Self(Arc::new((
            Mutex::new(BlockedState {
                released: false,
                written: Vec::new(),
            }),
            Condvar::new(),
        )))
    }

    fn release(&self) {
        let (lock, gate) = &*self.0;
        lock.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .released = true;
        gate.notify_all();
    }

    fn written(&self) -> Vec<u8> {
        self.0
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .written
            .clone()
    }
}

impl io::Write for BlockedSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let (lock, gate) = &*self.0;
        let mut state = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !state.released {
            state = gate
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        state.written.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "vrun-sinks-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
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

fn expected_payload(prefix: &str, count: usize) -> String {
    use std::fmt::Write as _;

    let mut payload = String::new();
    for index in 0..count {
        let _ = writeln!(payload, "{prefix}-{index:06}");
    }
    payload
}

fn fixture_command() -> Command {
    Command::new(std::env::current_exe().expect("current exe"))
        .args(["--ignored", "--exact", "sink_fixture", "--nocapture"])
        .env_clear()
}

/// Child fixture driven by `SINK_FIXTURE_*` variables (see the script-level
/// append fixture for the shared shape).
#[test]
#[ignore = "child fixture for sink tests"]
#[allow(clippy::zombie_processes)]
fn sink_fixture() {
    use std::io::Read as _;
    use std::io::Write as _;

    fn var(name: &str) -> String {
        std::env::var(name).unwrap_or_default()
    }
    fn count(name: &str) -> usize {
        var(name).parse().unwrap_or(0)
    }

    if let Ok(marker) = std::env::var("SINK_FIXTURE_MARKER") {
        let _ = fs::write(marker, b"started");
    }
    if let Ok(stdin_to) = std::env::var("SINK_FIXTURE_STDIN_TO") {
        let mut bytes = Vec::new();
        std::io::stdin()
            .read_to_end(&mut bytes)
            .expect("read stdin");
        fs::write(stdin_to, bytes).expect("write stdin capture");
    }

    let stdout = std::io::stdout();
    let mut stdout = stdout.lock();
    stdout
        .write_all(
            expected_payload(&var("SINK_FIXTURE_PREFIX"), count("SINK_FIXTURE_COUNT")).as_bytes(),
        )
        .expect("write fixture stdout");
    stdout.flush().expect("flush fixture stdout");
    drop(stdout);

    let stderr = std::io::stderr();
    let mut stderr = stderr.lock();
    stderr
        .write_all(
            expected_payload(
                &var("SINK_FIXTURE_STDERR_PREFIX"),
                count("SINK_FIXTURE_STDERR_COUNT"),
            )
            .as_bytes(),
        )
        .expect("write fixture stderr");
    stderr.flush().expect("flush fixture stderr");
    drop(stderr);

    let sleep_ms: u64 = var("SINK_FIXTURE_SLEEP_MS").parse().unwrap_or(0);
    if sleep_ms > 0 {
        std::thread::sleep(Duration::from_millis(sleep_ms));
    }
    let code: i32 = var("SINK_FIXTURE_EXIT").parse().unwrap_or(0);
    std::process::exit(code);
}

#[test]
fn command_remains_sync_with_sinks() {
    fn assert_sync<T: Sync>() {}
    assert_sync::<Command>();
}

#[test]
fn sink_is_honored_by_exec_and_output_with_empty_captures() {
    let sink = VecSink::default();
    let output = fixture_command()
        .env("SINK_FIXTURE_PREFIX", "out")
        .env("SINK_FIXTURE_COUNT", "2")
        .stdout_sink(sink.clone())
        .exec()
        .expect("exec with sink");
    assert!(output.is_ok());
    assert_eq!(output.stdout, b"");
    assert_eq!(output.stages[0].stdout, b"");
    assert_eq!(
        sink.bytes(),
        format!("{HARNESS_BANNER}{}", expected_payload("out", 2)).into_bytes()
    );

    let sink = VecSink::default();
    let output = fixture_command()
        .env("SINK_FIXTURE_STDERR_PREFIX", "err")
        .env("SINK_FIXTURE_STDERR_COUNT", "1")
        .stderr_sink(sink.clone())
        .output()
        .expect("output with stderr sink");
    assert!(output.is_ok());
    assert_eq!(output.stderr, b"");
    assert_eq!(sink.bytes(), expected_payload("err", 1).into_bytes());
}

#[test]
fn sink_and_stdio_setters_are_last_one_wins() {
    let sink = VecSink::default();
    let output = fixture_command()
        .env("SINK_FIXTURE_PREFIX", "out")
        .env("SINK_FIXTURE_COUNT", "1")
        .stdout_sink(sink.clone())
        .stdout(Stdio::piped())
        .exec()
        .expect("stdio after sink");
    assert_eq!(sink.bytes(), b"", "sink must be cleared by stdout()");
    assert_eq!(
        output.stdout,
        format!("{HARNESS_BANNER}{}", expected_payload("out", 1)).into_bytes()
    );

    let sink = VecSink::default();
    let output = fixture_command()
        .env("SINK_FIXTURE_PREFIX", "out")
        .env("SINK_FIXTURE_COUNT", "1")
        .stdout(Stdio::piped())
        .stdout_sink(sink.clone())
        .exec()
        .expect("sink after stdio");
    assert_eq!(output.stdout, b"");
    assert_eq!(
        sink.bytes(),
        format!("{HARNESS_BANNER}{}", expected_payload("out", 1)).into_bytes()
    );
}

#[test]
fn spawn_and_status_reject_sinks_without_starting() {
    let dir = Scratch::new();
    let marker = dir.path("started.marker");
    let spawned = fixture_command()
        .env("SINK_FIXTURE_MARKER", marker.to_str().unwrap())
        .env("SINK_FIXTURE_PREFIX", "out")
        .env("SINK_FIXTURE_COUNT", "1")
        .stdout_sink(VecSink::default())
        .spawn();
    assert!(
        matches!(
            spawned,
            Err(Error::Sink {
                stream: OutputStream::Stdout,
                ref source,
                ..
            }) if source.kind() == io::ErrorKind::Unsupported
        ),
        "spawn must reject sinks explicitly, got {spawned:?}"
    );
    assert!(!marker.exists(), "spawn started a process despite the sink");

    let status = fixture_command()
        .env("SINK_FIXTURE_MARKER", marker.to_str().unwrap())
        .env("SINK_FIXTURE_PREFIX", "out")
        .env("SINK_FIXTURE_COUNT", "1")
        .stderr_sink(VecSink::default())
        .status();
    assert!(
        matches!(
            status,
            Err(Error::Sink {
                stream: OutputStream::Stderr,
                ref source,
                ..
            }) if source.kind() == io::ErrorKind::Unsupported
        ),
        "status must reject sinks explicitly, got {status:?}"
    );
    assert!(
        !marker.exists(),
        "status started a process despite the sink"
    );
}

#[test]
fn run_and_quiet_override_sinks_without_writing() {
    let sink = VecSink::default();
    let output = fixture_command()
        .env("SINK_FIXTURE_PREFIX", "out")
        .env("SINK_FIXTURE_COUNT", "1")
        .stdout_sink(sink.clone())
        .run()
        .expect("run overrides sink");
    assert!(output.is_ok());
    assert_eq!(sink.bytes(), b"", "run() must drop the sink unwritten");

    let sink = VecSink::default();
    let output = fixture_command()
        .env("SINK_FIXTURE_PREFIX", "out")
        .env("SINK_FIXTURE_COUNT", "1")
        .stdout_sink(sink.clone())
        .quiet()
        .expect("quiet overrides sink");
    assert!(output.is_ok());
    assert_eq!(sink.bytes(), b"", "quiet() must drop the sink unwritten");
}

#[test]
fn middle_stage_sink_wins_and_downstream_sees_eof() {
    let dir = Scratch::new();
    let stdin_capture = dir.path("downstream.stdin");
    let sink = VecSink::default();
    let output = fixture_command()
        .env("SINK_FIXTURE_PREFIX", "out")
        .env("SINK_FIXTURE_COUNT", "2")
        .stdout_sink(sink.clone())
        .pipe(fixture_command().env("SINK_FIXTURE_STDIN_TO", stdin_capture.to_str().unwrap()))
        .exec()
        .expect("middle-stage sink pipeline");
    assert!(
        output.is_ok(),
        "code {} stderr {:?}",
        output.code,
        output.error_text()
    );
    assert_eq!(
        sink.bytes(),
        format!("{HARNESS_BANNER}{}", expected_payload("out", 2)).into_bytes()
    );
    assert_eq!(
        fs::read(&stdin_capture).expect("downstream stdin capture"),
        b"",
        "downstream must see EOF when the middle stage sinks its stdout"
    );
}

#[test]
fn partial_writes_are_looped_to_completion() {
    let written = Arc::new(Mutex::new(Vec::new()));
    let output = fixture_command()
        .env("SINK_FIXTURE_PREFIX", "out")
        .env("SINK_FIXTURE_COUNT", "3")
        .stdout_sink(PartialSink(Arc::clone(&written)))
        .exec()
        .expect("partial sink exec");
    assert!(output.is_ok());
    assert_eq!(
        written
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone(),
        format!("{HARNESS_BANNER}{}", expected_payload("out", 3)).into_bytes()
    );
}

#[test]
fn sink_bytes_are_exempt_from_the_capture_limit() {
    let sink = VecSink::default();
    let output = fixture_command()
        .env("SINK_FIXTURE_PREFIX", "out")
        .env("SINK_FIXTURE_COUNT", "10")
        .max_output_bytes(1)
        .fail_on_output_limit(true)
        .stdout_sink(sink.clone())
        .exec()
        .expect("sink streams past the capture limit");
    assert!(output.is_ok());
    assert_eq!(
        sink.bytes(),
        format!("{HARNESS_BANNER}{}", expected_payload("out", 10)).into_bytes()
    );
}

#[test]
fn failing_sink_kills_sleeping_child_promptly() {
    let started = Instant::now();
    let result = fixture_command()
        .env("SINK_FIXTURE_PREFIX", "out")
        .env("SINK_FIXTURE_COUNT", "4")
        .env("SINK_FIXTURE_SLEEP_MS", "10000")
        .stdout_sink(FailAfterSink {
            budget: Arc::new(AtomicUsize::new(0)),
        })
        .exec();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
    assert!(
        matches!(
            result,
            Err(Error::Sink {
                stage: 0,
                stream: OutputStream::Stdout,
                ref source,
                ..
            }) if source.to_string().contains("injected sink failure")
        ),
        "expected prompt sink error, got {result:?} after {elapsed:?}"
    );
}

#[test]
fn panicking_sink_is_reported_promptly_not_at_join() {
    let started = Instant::now();
    let result = fixture_command()
        .env("SINK_FIXTURE_PREFIX", "out")
        .env("SINK_FIXTURE_COUNT", "4")
        .env("SINK_FIXTURE_SLEEP_MS", "10000")
        .stdout_sink(PanicSink)
        .exec();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
    assert!(
        matches!(
            result,
            Err(Error::Sink {
                stream: OutputStream::Stdout,
                ref source,
                ..
            }) if source.to_string().contains("panicked")
        ),
        "expected prompt panic sink error, got {result:?} after {elapsed:?}"
    );
}

#[test]
fn flush_failure_after_normal_exit_is_a_sink_error() {
    let written = Arc::new(Mutex::new(Vec::new()));
    let result = fixture_command()
        .env("SINK_FIXTURE_PREFIX", "out")
        .env("SINK_FIXTURE_COUNT", "1")
        .stdout_sink(FlushFailSink(Arc::clone(&written)))
        .exec();
    assert!(
        matches!(
            result,
            Err(Error::Sink {
                stream: OutputStream::Stdout,
                ref source,
                ..
            }) if source.to_string().contains("injected flush failure")
        ),
        "expected flush sink error, got {result:?}"
    );
    assert_eq!(
        written
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone(),
        format!("{HARNESS_BANNER}{}", expected_payload("out", 1)).into_bytes()
    );
}

#[test]
fn blocked_sink_write_delays_return_past_deadline_until_released() {
    // Documented tradeoff: the deadline kills the child, but the join
    // waits for the blocked writer — return is not hard-bounded, and the
    // TimedOut outcome (recorded by the monitor first) is what surfaces.
    let sink = BlockedSink::new();
    let releaser = sink.clone();
    let command = fixture_command()
        .env("SINK_FIXTURE_PREFIX", "out")
        .env("SINK_FIXTURE_COUNT", "1")
        .env("SINK_FIXTURE_SLEEP_MS", "2000")
        .timeout(Duration::from_millis(300))
        .stdout_sink(sink);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let label = match command.exec() {
            Ok(output) => format!("ok:{}", output.code),
            Err(Error::TimedOut { .. }) => "timed-out".to_owned(),
            Err(Error::Sink { .. }) => "sink".to_owned(),
            Err(other) => format!("other:{other}"),
        };
        let _ = tx.send(label);
    });

    assert_eq!(
        rx.recv_timeout(Duration::from_millis(1500)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout),
        "execution must still be joining the blocked sink past the deadline"
    );
    releaser.release();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(2)),
        Ok("timed-out".to_owned())
    );
    let written = releaser.written();
    assert!(
        written
            .windows(expected_payload("out", 1).len())
            .any(|window| window == expected_payload("out", 1).as_bytes()),
        "payload must land before return, got {written:?}"
    );
    let settled_len = written.len();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(releaser.written().len(), settled_len, "wrote after return");
}

#[test]
fn sink_budget_is_validated_before_any_spawn() {
    assert_eq!(MAX_SINK_STREAMS, 64);
    // 34 stages x 2 sinks = 68 sink streams > the 64 budget. The program
    // does not exist, so a Spawn error would prove spawning was attempted;
    // the budget error must come first.
    let sink_stage = || {
        Command::new("vrun-sink-missing-child-xyz")
            .stdout_sink(VecSink::default())
            .stderr_sink(VecSink::default())
    };
    let mut pipeline = sink_stage().pipe(sink_stage());
    for _ in 0..32 {
        pipeline = pipeline.pipe(sink_stage());
    }
    let result = pipeline.exec();
    // Streams are counted stage by stage (stdout before stderr): stages
    // 0..32 contribute exactly 64, so the over-limit stream is stage 32's
    // stdout — the error must attribute that stream, not the first sink.
    assert!(
        matches!(
            result,
            Err(Error::Sink {
                stage: 32,
                stream: OutputStream::Stdout,
                ref source,
                ..
            }) if source.kind() == io::ErrorKind::InvalidInput
        ),
        "over-budget execution must fail before spawn (not Spawn), got {result:?}"
    );
}

#[test]
fn middle_stage_blocked_sink_is_joined_before_failure_return() {
    // Regression: only joining the *last* stdout reader detached middle
    // sink workers on failure paths. A blocked middle-stage writer must
    // hold the execution open until released, even past the deadline
    // that killed both stages, and must write nothing after return.
    let dir = Scratch::new();
    let sink = BlockedSink::new();
    let releaser = sink.clone();
    let stage_one = fixture_command()
        .env("SINK_FIXTURE_PREFIX", "out")
        .env("SINK_FIXTURE_COUNT", "1")
        .env("SINK_FIXTURE_SLEEP_MS", "2000")
        .timeout(Duration::from_millis(300))
        .stdout_sink(sink);
    let stage_two = fixture_command()
        .env(
            "SINK_FIXTURE_STDIN_TO",
            dir.path("downstream.stdin").to_str().unwrap(),
        )
        .env("SINK_FIXTURE_COUNT", "0");
    let pipeline = stage_one.pipe(stage_two);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let label = match pipeline.exec() {
            Ok(output) => format!("ok:{}", output.code),
            Err(Error::TimedOut { .. }) => "timed-out".to_owned(),
            Err(Error::Sink { stage, .. }) => format!("sink:{stage}"),
            Err(other) => format!("other:{other}"),
        };
        let _ = tx.send(label);
    });

    assert_eq!(
        rx.recv_timeout(Duration::from_millis(1500)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout),
        "execution returned while the middle-stage sink was still blocked"
    );
    releaser.release();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(2)),
        Ok("timed-out".to_owned()),
        "deadline remains the initiating failure after release"
    );
    let written = releaser.written();
    assert!(
        written
            .windows(expected_payload("out", 1).len())
            .any(|window| window == expected_payload("out", 1).as_bytes()),
        "middle payload must land before return, got {written:?}"
    );
    let settled_len = written.len();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(releaser.written().len(), settled_len, "wrote after return");
}

#[test]
fn middle_stage_failing_sink_attributes_to_its_stage() {
    let started = Instant::now();
    let result = fixture_command()
        .env("SINK_FIXTURE_PREFIX", "out")
        .env("SINK_FIXTURE_COUNT", "4")
        .env("SINK_FIXTURE_SLEEP_MS", "10000")
        .stdout_sink(FailAfterSink {
            budget: Arc::new(AtomicUsize::new(0)),
        })
        .pipe(fixture_command().env("SINK_FIXTURE_COUNT", "0"))
        .exec();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
    assert!(
        matches!(
            result,
            Err(Error::Sink {
                stage: 0,
                stream: OutputStream::Stdout,
                ..
            })
        ),
        "expected stage-0 sink error, got {result:?} after {elapsed:?}"
    );
}
