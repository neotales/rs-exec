//! Resolution and precedence for application-wide and caller-owned defaults.

mod support;

use std::time::Duration;

use neotales_exec::{
    CommandDefaults, Error, OutputLimitPolicy, OutputStream, defaults, reset_defaults, set_defaults,
};
use support::write;

struct DefaultsResetGuard;

impl Drop for DefaultsResetGuard {
    fn drop(&mut self) {
        reset_defaults();
    }
}

// Keep global mutation in one test; caller-owned baselines never depend on it.
#[test]
fn global_defaults_snapshot_once_and_resolve_per_stage() {
    let _reset = DefaultsResetGuard;
    let configured = CommandDefaults::new()
        .max_output_bytes(4)
        .fail_on_output_limit(true)
        .timeout(Duration::from_secs(10));
    assert_eq!(set_defaults(configured), CommandDefaults::new());
    assert_eq!(defaults(), configured);

    let err = write("abcdef").output().unwrap_err();
    assert!(
        matches!(
            err,
            Error::OutputTooLarge {
                stream: OutputStream::Stdout,
                limit: 4,
                ..
            }
        ),
        "unexpected error: {err:?}"
    );
    let out = write("abcdef")
        .output_limit_policy(OutputLimitPolicy::Truncate)
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"abcd");
    assert!(out.stdout_truncated);
    assert_eq!(
        write("abcdef").no_output_limit().output().unwrap().stdout,
        b"abcdef"
    );
    assert_eq!(
        write("abcdef").ignore_defaults().output().unwrap().stdout,
        b"abcdef"
    );

    // Clearing a limit on one stage does not clear a limit inherited by another.
    let err = write("x")
        .no_output_limit()
        .pipe(write("abcdef"))
        .output()
        .unwrap_err();
    assert!(
        matches!(err, Error::OutputTooLarge { limit: 4, .. }),
        "unexpected error: {err:?}"
    );
    let err = write("x")
        .ignore_defaults()
        .pipe(write("abcdef"))
        .output()
        .unwrap_err();
    assert!(
        matches!(err, Error::OutputTooLarge { limit: 4, .. }),
        "unexpected error: {err:?}"
    );

    let mut first = write("x");
    let _logger = first.add_logger(|_| {
        reset_defaults();
    });
    let err = first.pipe(write("abcdef")).output().unwrap_err();
    assert!(
        matches!(err, Error::OutputTooLarge { limit: 4, .. }),
        "unexpected error: {err:?}"
    );
    assert_eq!(defaults(), CommandDefaults::new());
}

#[test]
fn explicit_pipeline_overrides_survive_both_append_orders() {
    let base = CommandDefaults::new()
        .max_output_bytes(5)
        .fail_on_output_limit(true);
    let write_ = || write("abcdef");
    let overly_strict = || write("x").max_output_bytes(1).timeout(Duration::ZERO);
    let pipeline = || write("x").pipe(write("x")).with_defaults(base);

    let before = pipeline()
        .max_output_bytes(3)
        .fail_on_output_limit(false)
        .no_timeout()
        .pipe(overly_strict())
        .pipe(write_())
        .output()
        .unwrap();
    let after = pipeline()
        .pipe(overly_strict())
        .pipe(write_())
        .max_output_bytes(3)
        .fail_on_output_limit(false)
        .no_timeout()
        .output()
        .unwrap();
    assert_eq!(before.stdout, b"abc");
    assert_eq!(after.stdout, before.stdout);

    let parsed = pipeline()
        .no_output_limit()
        .pipe_parse(if cfg!(windows) {
            "cmd.exe /d /c exit"
        } else {
            "/bin/sh -c 'exit'"
        })
        .unwrap()
        .output()
        .unwrap();
    assert_eq!(parsed.stage_count(), 3);
}

#[test]
fn each_stage_can_choose_a_caller_owned_baseline() {
    let generous = CommandDefaults::new().max_output_bytes(7);
    let strict = CommandDefaults::new().max_output_bytes(1);
    let out = write("x")
        .ignore_defaults()
        .pipe(write("abcdef").with_defaults(generous))
        .with_defaults(strict)
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"abcdef");

    let out = write("x")
        .pipe(write("abcdef"))
        .with_defaults(strict)
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"a");
}
