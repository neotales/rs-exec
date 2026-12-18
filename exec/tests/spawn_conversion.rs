//! `try_into_std_for_spawn` conversion tests: hook timing/order, typed
//! rejection of sinks and effective policies, fidelity through a real
//! child, and temporary-file metadata.
//!
//! The fixture child is this test binary run under libtest with
//! `--nocapture` and exits via `std::process::exit`, so streams it writes
//! carry exactly the libtest banner plus payload. Global defaults and
//! global hooks are process-wide, so every test here serializes on one
//! lock and restores both even on panic.

use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use neotales_exec::{
    Command, CommandDefaults, CommandView, Error, OutputLimitPolicy, UnsupportedConversion,
    add_logger, set_defaults,
};

const HARNESS_BANNER: &str = "\nrunning 1 test\n";

static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Restores the previous global defaults on drop (including panic unwind).
struct RestoreDefaults(CommandDefaults);

impl Drop for RestoreDefaults {
    fn drop(&mut self) {
        set_defaults(self.0);
    }
}

fn install_defaults(configured: CommandDefaults) -> RestoreDefaults {
    RestoreDefaults(set_defaults(configured))
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "vrun-spawnconv-{}-{}-{}",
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

/// Child fixture: modes driven by `SPAWN_FIXTURE_*` variables.
/// `mode=env` (default) writes `echo=<value>` lines; `mode=stdin` copies
/// stdin to stdout; `mode=marker` just leaves the marker file.
#[test]
#[ignore = "child fixture for spawn conversion tests"]
fn spawn_fixture() {
    use std::io::Read as _;
    use std::io::Write as _;

    fn var(name: &str) -> String {
        std::env::var(name).unwrap_or_default()
    }

    if let Ok(marker) = std::env::var("SPAWN_FIXTURE_MARKER") {
        let _ = fs::write(marker, b"started");
    }
    let stdout = std::io::stdout();
    let mut stdout = stdout.lock();
    if var("SPAWN_FIXTURE_MODE") == "stdin" {
        let mut bytes = Vec::new();
        std::io::stdin()
            .read_to_end(&mut bytes)
            .expect("read stdin");
        stdout.write_all(&bytes).expect("write stdin bytes");
    } else {
        let echo = std::env::var("SPAWN_FIXTURE_ECHO").unwrap_or_else(|_| "<unset>".to_owned());
        let _ = writeln!(stdout, "echo={echo}");
        let _ = writeln!(
            stdout,
            "cwd={}",
            std::env::current_dir().expect("cwd").display()
        );
    }
    stdout.flush().expect("flush fixture stdout");
    std::process::exit(0);
}

fn fixture_command() -> Command {
    Command::new(std::env::current_exe().expect("current exe")).args([
        "--ignored",
        "--exact",
        "spawn_fixture",
        "--nocapture",
    ])
}

#[test]
fn command_remains_sync_with_and_without_sinks() {
    fn assert_sync<T: Sync>() {}
    assert_sync::<Command>();
}

#[test]
fn hooks_fire_once_in_order_at_conversion_not_at_spawn() {
    let _guard = serial();
    let _defaults = install_defaults(CommandDefaults::default());
    let order: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let record = |label: &'static str| {
        let order = Arc::clone(&order);
        move |view: &CommandView| {
            if view.program == "spawn-hook-probe" {
                order
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(format!(
                        "{label}:{}:{:?}",
                        view.program.to_string_lossy(),
                        view.args
                    ));
            }
        }
    };
    let global_one = add_logger(record("global1"));
    let global_two = add_logger(record("global2"));

    let mut command = Command::new("spawn-hook-probe")
        .arg("a1")
        .current_dir("/tmp");
    let instance = command.add_logger(record("instance"));

    let prepared = command.try_into_std_for_spawn().expect("conversion");
    drop(prepared); // dropping without spawning still logged exactly once
    assert_eq!(
        order
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone(),
        [
            "instance:spawn-hook-probe:[\"a1\"]",
            "global1:spawn-hook-probe:[\"a1\"]",
            "global2:spawn-hook-probe:[\"a1\"]",
        ],
        "instance hooks in registration order, then globals, once per conversion"
    );
    assert!(
        !instance.is_attached(),
        "instance logger detaches when the command is consumed"
    );

    // A failed std spawn after conversion does not fire again, and
    // spawning the converted command repeatedly does not either: the
    // conversion was the single log event.
    let mut command = Command::new("spawn-hook-probe").arg("a1");
    let _instance2 = command.add_logger(record("instance"));
    let mut prepared = command.try_into_std_for_spawn().expect("conversion");
    assert!(prepared.command.spawn().is_err(), "program does not exist");
    assert_eq!(
        order
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len(),
        6,
        "second conversion fires exactly one more round"
    );

    global_one.detach();
    global_two.detach();
}

#[test]
fn disabled_and_detached_hooks_do_not_fire_on_conversion() {
    let _guard = serial();
    let _defaults = install_defaults(CommandDefaults::default());
    let count = Arc::new(AtomicUsize::new(0));

    let counter = Arc::clone(&count);
    let mut detached = Command::new("spawn-hook-probe");
    let handle = detached.add_logger(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    handle.detach();
    detached
        .try_into_std_for_spawn()
        .expect("conversion with detached hook");
    assert_eq!(count.load(Ordering::SeqCst), 0, "detached hook fired");

    let counter = Arc::clone(&count);
    let mut command = Command::new("spawn-hook-probe");
    let _handle = command.add_logger(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    command
        .disable_logger()
        .try_into_std_for_spawn()
        .expect("conversion with disabled logging");
    assert_eq!(count.load(Ordering::SeqCst), 0, "disabled hook fired");
}

#[test]
fn conversion_rejections_fire_no_hooks() {
    let _guard = serial();
    let _defaults = install_defaults(CommandDefaults::default());
    let count = Arc::new(AtomicUsize::new(0));

    let counter = Arc::clone(&count);
    let mut command = Command::new("spawn-hook-probe");
    let _handle = command.add_logger(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    // timeout() consumes and returns the same command (hooks included).
    let command = command.timeout(Duration::from_secs(5));
    let result = command.try_into_std_for_spawn();
    assert!(
        matches!(
            result,
            Err(Error::UnsupportedConversion {
                reason: UnsupportedConversion::Timeout(_),
                ..
            })
        ),
        "expected timeout rejection, got {result:?}"
    );
    assert_eq!(count.load(Ordering::SeqCst), 0, "rejection fired hooks");
}

/// Builds a sink writer for conversion-rejection cases.
fn vec_sink() -> impl std::io::Write + Send + Sync + 'static {
    struct VecSink;
    impl std::io::Write for VecSink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    VecSink
}

#[test]
fn sink_rejections_follow_last_setter_wins() {
    let _guard = serial();
    let _defaults = install_defaults(CommandDefaults::default());

    let rejected = Command::new("spawn-hook-probe")
        .stdout_sink(vec_sink())
        .try_into_std_for_spawn();
    assert!(
        matches!(
            rejected,
            Err(Error::UnsupportedConversion {
                reason: UnsupportedConversion::StdoutSink,
                ..
            })
        ),
        "active stdout sink must reject, got {rejected:?}"
    );

    let rejected = Command::new("spawn-hook-probe")
        .stderr_sink(vec_sink())
        .try_into_std_for_spawn();
    assert!(
        matches!(
            rejected,
            Err(Error::UnsupportedConversion {
                reason: UnsupportedConversion::StderrSink,
                ..
            })
        ),
        "active stderr sink must reject, got {rejected:?}"
    );

    // A sink replaced by a stdio setter is no longer active.
    let accepted = Command::new("spawn-hook-probe")
        .stdout_sink(vec_sink())
        .stdout(Stdio::piped())
        .try_into_std_for_spawn();
    assert!(
        accepted.is_ok(),
        "replaced sink must not reject: {accepted:?}"
    );

    // Sink set last wins over an earlier stdio config.
    let rejected = Command::new("spawn-hook-probe")
        .stdout(Stdio::piped())
        .stdout_sink(vec_sink())
        .try_into_std_for_spawn();
    assert!(
        matches!(
            rejected,
            Err(Error::UnsupportedConversion {
                reason: UnsupportedConversion::StdoutSink,
                ..
            })
        ),
        "sink set last must reject, got {rejected:?}"
    );
}

#[test]
fn timeout_policy_matrix_rejects_and_opt_outs() {
    let _guard = serial();
    let _initial = install_defaults(CommandDefaults::new());

    // Global timeout rejects; explicit override value is the reported one;
    // no_timeout clears it.
    let _defaults = install_defaults(CommandDefaults::new().timeout(Duration::from_secs(5)));
    let rejected = Command::new("spawn-hook-probe").try_into_std_for_spawn();
    assert!(
        matches!(
            rejected,
            Err(Error::UnsupportedConversion {
                reason: UnsupportedConversion::Timeout(d),
                ..
            }) if d == Duration::from_secs(5)
        ),
        "global timeout must reject, got {rejected:?}"
    );
    let rejected = Command::new("spawn-hook-probe")
        .timeout(Duration::from_secs(7))
        .try_into_std_for_spawn();
    assert!(
        matches!(
            rejected,
            Err(Error::UnsupportedConversion {
                reason: UnsupportedConversion::Timeout(d),
                ..
            }) if d == Duration::from_secs(7)
        ),
        "explicit timeout must win in the reason, got {rejected:?}"
    );
    assert!(
        Command::new("spawn-hook-probe")
            .no_timeout()
            .try_into_std_for_spawn()
            .is_ok(),
        "no_timeout() must clear the global timeout"
    );
    assert!(
        Command::new("spawn-hook-probe")
            .ignore_defaults()
            .try_into_std_for_spawn()
            .is_ok(),
        "ignore_defaults() must preserve historical raw-spawn semantics"
    );
    let rejected = Command::new("spawn-hook-probe")
        .ignore_defaults()
        .timeout(Duration::from_secs(3))
        .try_into_std_for_spawn();
    assert!(
        matches!(
            rejected,
            Err(Error::UnsupportedConversion {
                reason: UnsupportedConversion::Timeout(d),
                ..
            }) if d == Duration::from_secs(3)
        ),
        "explicit timeout still rejects under ignore_defaults, got {rejected:?}"
    );
}

#[test]
fn output_limit_policy_matrix_rejects_and_opt_outs() {
    let _guard = serial();
    let _initial = install_defaults(CommandDefaults::new());

    // Output limit: effective limit rejects with its effective policy;
    // abort policy with no limit is inert; no_output_limit clears.
    let _defaults = install_defaults(
        CommandDefaults::new()
            .max_output_bytes(1024)
            .fail_on_output_limit(true),
    );
    let rejected = Command::new("spawn-hook-probe").try_into_std_for_spawn();
    assert!(
        matches!(
            rejected,
            Err(Error::UnsupportedConversion {
                reason: UnsupportedConversion::OutputLimit {
                    limit: 1024,
                    policy: OutputLimitPolicy::Abort,
                },
                ..
            })
        ),
        "global limit+abort must reject, got {rejected:?}"
    );
    assert!(
        Command::new("spawn-hook-probe")
            .no_output_limit()
            .try_into_std_for_spawn()
            .is_ok(),
        "no_output_limit() must make the abort policy inert"
    );
    let _defaults = install_defaults(CommandDefaults::new().fail_on_output_limit(true));
    assert!(
        Command::new("spawn-hook-probe")
            .try_into_std_for_spawn()
            .is_ok(),
        "abort policy without an effective limit must not reject"
    );
}

#[test]
fn isolation_policy_matrix_rejects_and_opt_outs() {
    let _guard = serial();
    let _initial = install_defaults(CommandDefaults::new());

    // Isolation: global true rejects, explicit false and ignore_defaults pass.
    let _defaults = install_defaults(CommandDefaults::new().isolate_process_tree(true));
    let rejected = Command::new("spawn-hook-probe").try_into_std_for_spawn();
    assert!(
        matches!(
            rejected,
            Err(Error::UnsupportedConversion {
                reason: UnsupportedConversion::Isolation,
                ..
            })
        ),
        "global isolation must reject, got {rejected:?}"
    );
    assert!(
        Command::new("spawn-hook-probe")
            .isolate_process_tree(false)
            .try_into_std_for_spawn()
            .is_ok(),
        "explicit isolation=false must override the global"
    );
    assert!(
        Command::new("spawn-hook-probe")
            .ignore_defaults()
            .try_into_std_for_spawn()
            .is_ok(),
        "ignore_defaults() must preserve historical raw-spawn semantics"
    );
    let rejected = Command::new("spawn-hook-probe")
        .ignore_defaults()
        .isolate_process_tree(true)
        .try_into_std_for_spawn();
    assert!(
        matches!(
            rejected,
            Err(Error::UnsupportedConversion {
                reason: UnsupportedConversion::Isolation,
                ..
            })
        ),
        "explicit isolation still rejects under ignore_defaults, got {rejected:?}"
    );
}

#[test]
fn conversion_preserves_env_cwd_and_stdio_through_real_child() {
    let _guard = serial();
    let _defaults = install_defaults(CommandDefaults::default());
    let dir = Scratch::new();

    let out_path = dir.path("out.txt");
    let out_file = fs::File::create(&out_path).expect("create stdout file");
    let mut prepared = fixture_command()
        .env_clear()
        .env("SPAWN_FIXTURE_ECHO", "hello-env")
        .env_remove("SPAWN_FIXTURE_ECHO") // removed, then set below wins order? env_remove then env set
        .env("SPAWN_FIXTURE_ECHO", "hello-env")
        .current_dir(&dir.0)
        .stdout(Stdio::from(out_file))
        .try_into_std_for_spawn()
        .expect("conversion");
    let status = prepared
        .command
        .spawn()
        .expect("std spawn")
        .wait()
        .expect("wait");
    assert!(status.success());
    let content = fs::read_to_string(&out_path).expect("read child stdout");
    assert!(
        content.contains("echo=hello-env\n"),
        "env did not reach child: {content:?}"
    );
    // Compare canonical forms of both sides: macOS reports /var temp
    // dirs as /private/var/..., and Windows may report the short-name
    // (8.3) form while canonicalize yields the verbatim long form.
    let expected_cwd = fs::canonicalize(&dir.0).expect("canonical scratch dir");
    let cwd_matches = content.lines().any(|line| {
        line.strip_prefix("cwd=")
            .and_then(|reported| fs::canonicalize(reported).ok())
            .is_some_and(|actual| actual == expected_cwd)
    });
    assert!(
        cwd_matches,
        "cwd did not reach child (expected {}): {content:?}",
        expected_cwd.display()
    );

    // stdin redirection through conversion.
    let in_path = dir.path("in.txt");
    fs::write(&in_path, b"stdin-bytes").expect("write stdin file");
    let out_path = dir.path("out2.txt");
    let out_file = fs::File::create(&out_path).expect("create stdout 2");
    let mut prepared = fixture_command()
        .env_clear()
        .env("SPAWN_FIXTURE_MODE", "stdin")
        .stdin(Stdio::from(
            fs::File::open(&in_path).expect("open stdin file"),
        ))
        .stdout(Stdio::from(out_file))
        .try_into_std_for_spawn()
        .expect("conversion");
    let status = prepared
        .command
        .spawn()
        .expect("std spawn")
        .wait()
        .expect("wait");
    assert!(status.success());
    assert_eq!(
        fs::read_to_string(&out_path).expect("read child stdout 2"),
        format!("{HARNESS_BANNER}stdin-bytes")
    );

    // env_remove actually removes: clear+set then remove wins last.
    let out_path = dir.path("out3.txt");
    let out_file = fs::File::create(&out_path).expect("create stdout 3");
    let mut prepared = fixture_command()
        .env_clear()
        .env("SPAWN_FIXTURE_ECHO", "gone")
        .env_remove("SPAWN_FIXTURE_ECHO")
        .stdout(Stdio::from(out_file))
        .try_into_std_for_spawn()
        .expect("conversion");
    let status = prepared
        .command
        .spawn()
        .expect("std spawn")
        .wait()
        .expect("wait");
    assert!(status.success());
    let content = fs::read_to_string(&out_path).expect("read child stdout 3");
    assert!(
        content.contains("echo=<unset>"),
        "env_remove lost: {content:?}"
    );
}

#[cfg(unix)]
#[test]
fn conversion_preserves_argv_through_real_child() {
    let _guard = serial();
    let _defaults = install_defaults(CommandDefaults::default());
    let mut prepared = Command::new("sh")
        .args([
            "-c",
            "printf '%s|%s' \"$1\" \"$2\"",
            "sh",
            "hello world",
            "second",
        ])
        .stdout(Stdio::piped())
        .try_into_std_for_spawn()
        .expect("conversion");
    let output = prepared.command.output().expect("std output");
    assert!(output.status.success());
    assert_eq!(output.stdout, b"hello world|second");
}

#[cfg(windows)]
#[test]
fn conversion_preserves_raw_windows_args_through_real_child() {
    let _guard = serial();
    let _defaults = install_defaults(CommandDefaults::default());
    let mut prepared = Command::new("cmd.exe")
        .raw_arg("/c")
        .arg("echo")
        .raw_arg("hello world")
        .stdout(Stdio::piped())
        .try_into_std_for_spawn()
        .expect("conversion");
    let output = prepared.command.output().expect("std output");
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "hello world"
    );
}

#[test]
fn temporary_file_metadata_is_returned_intact_and_never_deleted() {
    let _guard = serial();
    let dir = Scratch::new();
    let temp_path = dir.path("held.tmp");
    fs::write(&temp_path, b"held").expect("write temp file");

    let prepared = Command::new("spawn-hook-probe")
        .with_temp_file(temp_path.clone())
        .try_into_std_for_spawn()
        .expect("conversion");
    assert_eq!(
        prepared.temporary_file.as_deref(),
        Some(temp_path.as_path())
    );
    let (command, temporary_file) = prepared.into_parts();
    assert_eq!(command.get_program(), "spawn-hook-probe");
    assert_eq!(temporary_file.as_deref(), Some(temp_path.as_path()));
    drop(command);
    drop(temporary_file);
    assert!(
        temp_path.exists(),
        "conversion must never delete temp metadata"
    );

    let prepared = Command::new("spawn-hook-probe")
        .try_into_std_for_spawn()
        .expect("conversion without temp file");
    assert_eq!(prepared.temporary_file, None);
}

#[test]
fn converted_command_spawns_repeatedly_but_logs_once() {
    let _guard = serial();
    let _defaults = install_defaults(CommandDefaults::default());
    let dir = Scratch::new();
    let marker = dir.path("runs.marker");
    let count = Arc::new(AtomicUsize::new(0));
    let mut command = fixture_command()
        .env_clear()
        .env("SPAWN_FIXTURE_MARKER", marker.to_str().unwrap())
        .env("SPAWN_FIXTURE_MODE", "marker");
    let counter = Arc::clone(&count);
    let _handle = command.add_logger(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    let mut prepared = command
        .stdout(Stdio::null())
        .try_into_std_for_spawn()
        .expect("conversion");
    assert_eq!(count.load(Ordering::SeqCst), 1);

    for _ in 0..2 {
        let status = prepared
            .command
            .spawn()
            .expect("spawn")
            .wait()
            .expect("wait");
        assert!(status.success());
    }
    assert!(marker.exists());
    assert_eq!(
        count.load(Ordering::SeqCst),
        1,
        "repeated std spawns must not re-fire conversion hooks"
    );
}
