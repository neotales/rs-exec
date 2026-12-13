//! Application-wide execution defaults for [`Command`](crate::Command) and
//! [`Pipeline`](crate::Pipeline).

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

/// How a captured stream behaves when it exceeds its configured byte limit.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum OutputLimitPolicy {
    /// Retain up to the stream's limit and drain/discard excess bytes until exit,
    /// recording `stdout_truncated` / `stderr_truncated`.
    #[default]
    Truncate,
    /// Terminate the process (or isolated process tree) and return
    /// [`Error::OutputTooLarge`](crate::Error::OutputTooLarge) as soon as a stream exceeds its limit.
    Abort,
}

impl OutputLimitPolicy {
    pub(crate) const fn from_abort(enabled: bool) -> Self {
        if enabled { Self::Abort } else { Self::Truncate }
    }
}

/// Application-wide default settings applied when executing commands or pipelines.
///
/// Global defaults are resolved at execution time by [`Command::output`](crate::Command::output),
/// [`Command::exec`](crate::Command::exec), [`Command::run`](crate::Command::run),
/// [`Command::quiet`](crate::Command::quiet), [`Command::status`](crate::Command::status), and
/// [`Pipeline`](crate::Pipeline) execution methods
/// ([`Command::spawn`](crate::Command::spawn) returns a raw [`std::process::Child`] and only
/// fires logging hooks). Per-command setters override their base defaults; a pipeline reduces the
/// stage policies before applying its own explicit overrides. Use
/// [`Command::with_defaults`](crate::Command::with_defaults) or
/// [`Pipeline::with_defaults`](crate::Pipeline::with_defaults) to supply a caller-owned snapshot,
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
        self.output_limit_policy = OutputLimitPolicy::from_abort(fail);
        self
    }

    /// Defaults commands to a process group (Unix) or job object (Windows) so cleanup can
    /// attempt to terminate descendants. See [`crate::Command::isolate_process_tree`] for limits.
    #[must_use]
    pub const fn isolate_process_tree(mut self, isolate: bool) -> Self {
        self.isolate_process_tree = isolate;
        self
    }

    /// Sets the default execution deadline. See [`crate::Command::timeout`] for what it covers
    /// and how cleanup failures are reported.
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
///
/// Use this for startup configuration. To apply a policy without changing other callers'
/// defaults, pass a snapshot to [`Command::with_defaults`](crate::Command::with_defaults).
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

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CaptureOverrides {
    pub(crate) limit: Option<usize>,
    pub(crate) policy: Option<OutputLimitPolicy>,
}

#[derive(Clone, Copy)]
pub(crate) struct CaptureConfig {
    pub(crate) limit: Option<usize>,
    pub(crate) policy: OutputLimitPolicy,
}

impl CaptureConfig {
    pub(crate) fn aborts(self) -> bool {
        self.limit.is_some() && self.policy == OutputLimitPolicy::Abort
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ExecutionOverrides {
    max_output_bytes: Override<usize>,
    output_limit_policy: Option<OutputLimitPolicy>,
    isolate_process_tree: Option<bool>,
    timeout: Override<Duration>,
    base: Option<CommandDefaults>,
    ignore_defaults: bool,
}

impl ExecutionOverrides {
    pub(crate) const fn limit(&mut self, limit: Option<usize>) {
        self.max_output_bytes = match limit {
            Some(limit) => Override::Set(limit),
            None => Override::Clear,
        };
    }

    pub(crate) const fn policy(&mut self, policy: OutputLimitPolicy) {
        self.output_limit_policy = Some(policy);
    }

    pub(crate) const fn isolate(&mut self, isolate: bool) {
        self.isolate_process_tree = Some(isolate);
    }

    pub(crate) const fn timeout(&mut self, timeout: Option<Duration>) {
        self.timeout = match timeout {
            Some(timeout) => Override::Set(timeout),
            None => Override::Clear,
        };
    }

    pub(crate) const fn ignore_defaults(&mut self) {
        self.ignore_defaults = true;
    }

    pub(crate) const fn with_defaults(&mut self, defaults: CommandDefaults) {
        self.base = Some(defaults);
    }

    pub(crate) fn base(self, fallback: CommandDefaults) -> CommandDefaults {
        if self.ignore_defaults {
            CommandDefaults::new()
        } else {
            self.base.unwrap_or(fallback)
        }
    }

    pub(crate) fn apply(self, base: CommandDefaults) -> CommandDefaults {
        CommandDefaults {
            max_output_bytes: self.max_output_bytes.resolve(base.max_output_bytes),
            output_limit_policy: self.output_limit_policy.unwrap_or(base.output_limit_policy),
            isolate_process_tree: self
                .isolate_process_tree
                .unwrap_or(base.isolate_process_tree),
            timeout: self.timeout.resolve(base.timeout),
        }
    }

    pub(crate) fn capture(
        self,
        fallback: CommandDefaults,
        stream: CaptureOverrides,
    ) -> CaptureConfig {
        // The shared pipeline fallback has already been reduced from the stages.
        // A pipeline's explicit settings also take precedence over stream overrides.
        CaptureConfig {
            limit: self
                .max_output_bytes
                .resolve(stream.limit.or(fallback.max_output_bytes)),
            policy: self
                .output_limit_policy
                .or(stream.policy)
                .unwrap_or(fallback.output_limit_policy),
        }
    }
}

impl CommandDefaults {
    pub(crate) fn reduce(self, other: Self) -> Self {
        fn minimum<T: Ord>(left: Option<T>, right: Option<T>) -> Option<T> {
            match (left, right) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (Some(value), None) | (None, Some(value)) => Some(value),
                (None, None) => None,
            }
        }

        Self {
            max_output_bytes: minimum(self.max_output_bytes, other.max_output_bytes),
            output_limit_policy: if other.output_limit_policy == OutputLimitPolicy::Abort {
                OutputLimitPolicy::Abort
            } else {
                self.output_limit_policy
            },
            isolate_process_tree: self.isolate_process_tree || other.isolate_process_tree,
            timeout: minimum(self.timeout, other.timeout),
        }
    }
}
