//! Application-wide execution defaults for [`Command`](crate::Command) and
//! [`Pipeline`](crate::Pipeline).

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

/// How a captured stream behaves when it exceeds `max_output_bytes`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OutputLimitPolicy {
    /// Retain up to `max_output_bytes` per stream and drain/discard excess bytes until exit,
    /// recording `stdout_truncated` / `stderr_truncated`.
    #[default]
    Truncate,
    /// Terminate the process (or isolated process tree) and return
    /// [`Error::OutputTooLarge`](crate::Error::OutputTooLarge) as soon as a stream exceeds
    /// `max_output_bytes`.
    Abort,
}

/// Application-wide default settings applied when executing commands or pipelines.
///
/// Global defaults are resolved at execution time by [`Command::output`](crate::Command::output),
/// [`Command::exec`](crate::Command::exec), [`Command::run`](crate::Command::run),
/// [`Command::quiet`](crate::Command::quiet), and [`Pipeline`](crate::Pipeline) execution methods
/// ([`Command::spawn`](crate::Command::spawn) returns a raw [`std::process::Child`] and only
/// fires logging hooks). Per-command and per-pipeline setters always override global defaults,
/// and [`Command::ignore_defaults`](crate::Command::ignore_defaults) or
/// [`Pipeline::ignore_defaults`](crate::Pipeline::ignore_defaults) opts out completely.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CommandDefaults {
    max_output_bytes: Option<usize>,
    output_limit_policy: OutputLimitPolicy,
    isolate_process_tree: bool,
    timeout: Option<Duration>,
}

impl CommandDefaults {
    /// Creates an empty [`CommandDefaults`] matching the crate's out-of-the-box behaviour:
    /// unbounded output (truncating policy if limited), no process-tree isolation, and no timeout.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            max_output_bytes: None,
            output_limit_policy: OutputLimitPolicy::Truncate,
            isolate_process_tree: false,
            timeout: None,
        }
    }

    /// Sets the default per-stream capture limit in bytes (`stdout` or `stderr`).
    #[must_use]
    pub const fn max_output_bytes(mut self, limit: usize) -> Self {
        self.max_output_bytes = Some(limit);
        self
    }

    /// Removes the default per-stream capture limit.
    #[must_use]
    pub const fn no_output_limit(mut self) -> Self {
        self.max_output_bytes = None;
        self
    }

    /// Sets the default [`OutputLimitPolicy`] when a stream exceeds `max_output_bytes`.
    #[must_use]
    pub const fn output_limit_policy(mut self, policy: OutputLimitPolicy) -> Self {
        self.output_limit_policy = policy;
        self
    }

    /// Convenience helper setting [`OutputLimitPolicy::Abort`] when `fail` is `true` and
    /// [`OutputLimitPolicy::Truncate`] when `fail` is `false`.
    #[must_use]
    pub const fn fail_on_output_limit(mut self, fail: bool) -> Self {
        self.output_limit_policy = if fail {
            OutputLimitPolicy::Abort
        } else {
            OutputLimitPolicy::Truncate
        };
        self
    }

    /// Configures whether commands run inside a process group (Unix) or job object (Windows)
    /// by default so failures/timeouts kill the entire descendant tree.
    #[must_use]
    pub const fn isolate_process_tree(mut self, isolate: bool) -> Self {
        self.isolate_process_tree = isolate;
        self
    }

    /// Sets a default maximum execution duration before killing the process and returning
    /// [`Error::TimedOut`](crate::Error::TimedOut).
    #[must_use]
    pub const fn timeout(mut self, duration: Duration) -> Self {
        self.timeout = Some(duration);
        self
    }

    /// Removes the default execution timeout.
    #[must_use]
    pub const fn no_timeout(mut self) -> Self {
        self.timeout = None;
        self
    }

    /// Returns the configured default per-stream capture limit, if any.
    #[must_use]
    pub const fn get_max_output_bytes(&self) -> Option<usize> {
        self.max_output_bytes
    }

    /// Returns the configured default [`OutputLimitPolicy`].
    #[must_use]
    pub const fn get_output_limit_policy(&self) -> OutputLimitPolicy {
        self.output_limit_policy
    }

    /// Returns whether process-tree isolation is enabled by default.
    #[must_use]
    pub const fn get_isolate_process_tree(&self) -> bool {
        self.isolate_process_tree
    }

    /// Returns the configured default execution timeout, if any.
    #[must_use]
    pub const fn get_timeout(&self) -> Option<Duration> {
        self.timeout
    }
}

static DEFAULTS: Mutex<CommandDefaults> = Mutex::new(CommandDefaults::new());

/// Returns the current application-wide [`CommandDefaults`].
#[must_use]
pub fn defaults() -> CommandDefaults {
    *DEFAULTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Replaces the application-wide [`CommandDefaults`] and returns the previous value.
pub fn set_defaults(new_defaults: CommandDefaults) -> CommandDefaults {
    let mut guard = DEFAULTS.lock().unwrap_or_else(PoisonError::into_inner);
    std::mem::replace(&mut *guard, new_defaults)
}

/// Resets the application-wide [`CommandDefaults`] back to [`CommandDefaults::default()`] and
/// returns the previous value.
#[allow(clippy::must_use_candidate)]
pub fn reset_defaults() -> CommandDefaults {
    set_defaults(CommandDefaults::default())
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Override<T> {
    #[default]
    Inherit,
    Clear,
    Set(T),
}

impl<T: Copy> Override<T> {
    pub(crate) fn resolve(self, default: Option<T>) -> Option<T> {
        match self {
            Self::Inherit => default,
            Self::Clear => None,
            Self::Set(value) => Some(value),
        }
    }
}
