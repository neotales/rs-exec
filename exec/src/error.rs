//! The error type shared by commands, pipelines, and executable lookups.

use std::fmt;
use std::io;
use std::process::ExitStatus;
use std::time::Duration;

/// Which standard stream exceeded a configured output limit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutputStream {
    /// Standard output (`stdout`).
    Stdout,
    /// Standard error (`stderr`).
    Stderr,
}

impl fmt::Display for OutputStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stdout => formatter.write_str("stdout"),
            Self::Stderr => formatter.write_str("stderr"),
        }
    }
}

/// A command or a lookup that could not start, could not finish, or exited non-zero.
#[non_exhaustive]
pub enum Error {
    /// The command text had no program name in it.
    EmptyCommand,
    /// The command text contains invalid quoting.
    Parse(neotales_args::SplitError),
    /// A program, argument, environment entry, or directory is invalid.
    InvalidInput {
        /// The input field, without its contents.
        field: &'static str,
    },
    /// Raw spawn would drop a file that may still be needed by the child.
    OwnedTempFile,
    /// The program could not be started.
    Spawn {
        /// The program that was not started.
        program: std::ffi::OsString,
        /// What the operating system reported.
        source: io::Error,
    },
    /// The program started but its exit status could not be collected.
    Wait {
        /// The program whose status was not collected.
        program: std::ffi::OsString,
        /// What the operating system reported.
        source: io::Error,
    },
    /// The program ended without an exit code, because a signal killed it.
    Terminated {
        /// The program that was killed.
        program: std::ffi::OsString,
        /// The original native exit status, including the Unix signal.
        status: ExitStatus,
    },
    /// The program exited with a non-zero code.
    ///
    /// [`crate::Output::to_error`] produces this from an [`crate::Output`]; a non-zero exit is not
    /// an error until the caller asks for one.
    Failed {
        /// The program that exited non-zero.
        program: std::ffi::OsString,
        /// The exit code.
        code: i32,
        /// Standard error as text, possibly empty.
        stderr: String,
    },
    /// No executable was found for a registered name.
    NotFound {
        /// The name that was looked up.
        name: String,
    },
    /// Executable lookup failed for a reason other than a missing executable.
    Lookup(crate::ResolveError),
    /// A captured stream exceeded the configured byte limit under
    /// [`crate::OutputLimitPolicy::Abort`].
    OutputTooLarge {
        /// The program whose output exceeded the limit.
        program: std::ffi::OsString,
        /// The stream (`stdout` or `stderr`) that exceeded the limit.
        stream: OutputStream,
        /// The per-stream byte limit.
        limit: usize,
    },
    /// The command or pipeline exceeded its configured timeout and was terminated.
    TimedOut {
        /// The program that timed out.
        program: std::ffi::OsString,
        /// The timeout duration that elapsed.
        duration: Duration,
    },
    /// A worker could not read a piped stream or panicked.
    Capture {
        /// The program whose stream could not be drained.
        program: std::ffi::OsString,
        /// The stream being drained.
        stream: OutputStream,
        /// The I/O failure, or a generic error if the worker panicked.
        source: io::Error,
    },
    /// A termination signal failed, or processes or pipe readers did not stop in the grace period.
    CleanupIncomplete {
        /// The original failure that initiated cleanup.
        cause: Box<Error>,
    },
    /// Removing an owned temporary file or its private directory failed.
    TempCleanup {
        /// What the filesystem reported.
        source: io::Error,
    },
}

impl fmt::Debug for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Error({self})")
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyCommand => formatter.write_str("the command text has no program"),
            Self::Parse(source) => write!(formatter, "{source}"),
            Self::InvalidInput { field } => write!(formatter, "invalid process {field}"),
            Self::OwnedTempFile => {
                formatter.write_str("raw spawn requires persisting the owned temporary file")
            }
            Self::Spawn { source, .. } => {
                write!(formatter, "failed to start process ({:?})", source.kind())
            }
            Self::Wait { source, .. } => {
                write!(
                    formatter,
                    "failed to wait for process ({:?})",
                    source.kind()
                )
            }
            Self::Terminated { status, .. } => {
                write!(
                    formatter,
                    "process terminated without an exit code ({status})"
                )
            }
            Self::Failed { code, .. } => write!(formatter, "process failed with code {code}"),
            Self::NotFound { .. } => formatter.write_str("executable not found"),
            Self::Lookup(source) => write!(formatter, "{source}"),
            Self::OutputTooLarge { stream, limit, .. } => {
                write!(formatter, "{stream} exceeded the {limit}-byte limit")
            }
            Self::TimedOut { duration, .. } => {
                write!(formatter, "process timed out after {duration:?}")
            }
            Self::Capture { stream, source, .. } => {
                write!(formatter, "failed to drain {stream} ({:?})", source.kind())
            }
            Self::CleanupIncomplete { cause } => {
                write!(formatter, "{cause}; cleanup did not finish")
            }
            Self::TempCleanup { source } => {
                write!(
                    formatter,
                    "failed to remove temporary script ({:?})",
                    source.kind()
                )
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Spawn { source, .. }
            | Self::Wait { source, .. }
            | Self::Capture { source, .. }
            | Self::TempCleanup { source } => Some(source),
            Self::Parse(source) => Some(source),
            Self::Lookup(source) => Some(source),
            Self::CleanupIncomplete { cause } => Some(cause.as_ref()),
            _ => None,
        }
    }
}
