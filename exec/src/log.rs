//! The logging hook that fires once per execution, immediately before the
//! process starts — or, for `try_into_std_for_spawn` conversions, once per
//! successful conversion, which is the log event rather than the eventual
//! std spawn.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

/// A snapshot of a command, handed to a logging hook.
///
/// The view deliberately carries no environment: a hook is a log point, and environment values are
/// the usual place a secret sits.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandView {
    /// The program as the caller set it, before any `PATH` resolution.
    pub program: OsString,
    /// The arguments, in order, with the environment left out.
    pub args: Vec<OsString>,
    /// The working directory, when the caller set one.
    pub current_dir: Option<PathBuf>,
}

/// The hook a command or the package holds.
pub(crate) type Hook = Arc<dyn Fn(&CommandView) + Send + Sync>;

pub(crate) struct LoggerEntry {
    pub(crate) id: u64,
    pub(crate) hook: Hook,
}

pub(crate) type LoggerList = Arc<Mutex<Vec<LoggerEntry>>>;

static NEXT_LOGGER_ID: AtomicU64 = AtomicU64::new(1);
static GLOBAL_LOGGER_COUNT: AtomicUsize = AtomicUsize::new(0);
static LOGGERS: Mutex<Vec<LoggerEntry>> = Mutex::new(Vec::new());

#[derive(Clone, Debug)]
enum LoggerTarget {
    Global,
    Command(Weak<Mutex<Vec<LoggerEntry>>>),
}

/// A disposable handle for a registered logging hook.
///
/// Dropping this handle leaves the logger active; call [`LoggerHandle::detach`] to remove it from
/// intercepting future spawns.
#[derive(Clone, Debug)]
pub struct LoggerHandle {
    id: u64,
    target: LoggerTarget,
}

impl LoggerHandle {
    /// Detaches this logger so it no longer intercepts command executions.
    ///
    /// Calling `detach` more than once, or after the owning [`crate::Command`] has been dropped,
    /// is a no-op.
    pub fn detach(&self) {
        match &self.target {
            LoggerTarget::Global => {
                let mut guard = loggers().lock().unwrap_or_else(PoisonError::into_inner);
                guard.retain(|entry| entry.id != self.id);
                GLOBAL_LOGGER_COUNT.store(guard.len(), Ordering::Release);
            }
            LoggerTarget::Command(weak) => {
                if let Some(list) = weak.upgrade() {
                    list.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .retain(|entry| entry.id != self.id);
                }
            }
        }
    }

    /// Whether this logger is still attached to its target.
    #[must_use]
    pub fn is_attached(&self) -> bool {
        match &self.target {
            LoggerTarget::Global => loggers()
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .any(|entry| entry.id == self.id),
            LoggerTarget::Command(weak) => weak.upgrade().is_some_and(|list| {
                list.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .iter()
                    .any(|entry| entry.id == self.id)
            }),
        }
    }
}

fn loggers() -> &'static Mutex<Vec<LoggerEntry>> {
    &LOGGERS
}

fn next_id() -> u64 {
    NEXT_LOGGER_ID.fetch_add(1, Ordering::Relaxed)
}

/// Registers a global logging hook that fires before any process starts through this crate.
///
/// Multiple hooks may be active at once and run in registration order unless a command disabled
/// logging. Call [`LoggerHandle::detach`] on the returned handle to stop this hook from
/// intercepting future calls.
#[must_use]
pub fn add_logger(hook: impl Fn(&CommandView) + Send + Sync + 'static) -> LoggerHandle {
    let id = next_id();
    let mut guard: MutexGuard<'_, Vec<LoggerEntry>> =
        loggers().lock().unwrap_or_else(PoisonError::into_inner);
    guard.push(LoggerEntry {
        id,
        hook: Arc::new(hook),
    });
    GLOBAL_LOGGER_COUNT.store(guard.len(), Ordering::Release);
    LoggerHandle {
        id,
        target: LoggerTarget::Global,
    }
}

pub(crate) fn has_global_loggers() -> bool {
    GLOBAL_LOGGER_COUNT.load(Ordering::Acquire) > 0
}

pub(crate) fn add_instance_logger(list: &LoggerList, hook: Hook) -> LoggerHandle {
    let id = next_id();
    list.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(LoggerEntry { id, hook });
    LoggerHandle {
        id,
        target: LoggerTarget::Command(Arc::downgrade(list)),
    }
}

pub(crate) fn global_hooks() -> Vec<Hook> {
    loggers()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .map(|entry| Arc::clone(&entry.hook))
        .collect()
}
