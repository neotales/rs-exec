//! Integration tests for application-wide global [`CommandDefaults`].

#![cfg(unix)]

use std::sync::Mutex;
use std::time::Duration;

use neotales_exec::{
    Command, CommandDefaults, Error, OutputLimitPolicy, OutputStream, defaults, reset_defaults,
    set_defaults, which,
};

static DEFAULTS_LOCK: Mutex<()> = Mutex::new(());

struct DefaultsResetGuard;

impl Drop for DefaultsResetGuard {
    fn drop(&mut self) {
        reset_defaults();
    }
}

#[test]
fn global_defaults_apply_and_per_command_overrides_win() {
    if which("sh").is_none() || which("sleep").is_none() {
        return;
    }

    let _lock = DEFAULTS_LOCK.lock().expect("defaults lock");
    let _reset = DefaultsResetGuard;

    let initial = defaults();
    assert_eq!(initial, CommandDefaults::default());

    let configured = CommandDefaults::new()
        .max_output_bytes(16)
        .fail_on_output_limit(true)
        .isolate_process_tree(true)
        .timeout(Duration::from_millis(250));
    let prev = set_defaults(configured);
    assert_eq!(prev, initial);
    assert_eq!(defaults(), configured);

    // Inherits global max_output_bytes + Abort policy.
    let aborted = Command::new("sh")
        .args(["-c", "printf '0123456789abcdefX'"])
        .output()
        .expect_err("inherits global limit abort");
    assert!(matches!(
        aborted,
        Error::OutputTooLarge {
            stream: OutputStream::Stdout,
            limit: 16,
            ..
        }
    ));

    // Inherits global timeout.
    let timed_out = Command::new("sh")
        .args(["-c", "sleep 5"])
        .output()
        .expect_err("inherits global timeout");
    assert!(matches!(timed_out, Error::TimedOut { .. }));

    // Per-command Truncate policy overrides global Abort while keeping global max_output_bytes.
    let truncated = Command::new("sh")
        .args(["-c", "printf '0123456789abcdefX'"])
        .output_limit_policy(OutputLimitPolicy::Truncate)
        .output()
        .expect("per-command truncate overrides global abort");
    assert!(truncated.is_ok());
    assert_eq!(truncated.stdout, b"0123456789abcdef");
    assert!(truncated.stdout_truncated);

    // Per-command no_output_limit() removes global limit.
    let unlimited = Command::new("sh")
        .args(["-c", "printf '0123456789abcdef0123456789abcdef'"])
        .no_output_limit()
        .output()
        .expect("no_output_limit overrides global limit");
    assert_eq!(unlimited.stdout.len(), 32);
    assert!(!unlimited.stdout_truncated);

    // Per-command no_timeout() removes global timeout.
    let not_timed_out = Command::new("sh")
        .args(["-c", "sleep 0.35 && printf 'done'"])
        .no_timeout()
        .output()
        .expect("no_timeout overrides global timeout");
    assert_eq!(not_timed_out.text(), "done");

    // ignore_defaults() opts out of all global settings.
    let ignored = Command::new("sh")
        .args([
            "-c",
            "sleep 0.35 && printf '0123456789abcdef0123456789abcdef'",
        ])
        .ignore_defaults()
        .output()
        .expect("ignore_defaults bypasses global defaults");
    assert_eq!(ignored.stdout.len(), 32);
    assert!(!ignored.stdout_truncated);
}
