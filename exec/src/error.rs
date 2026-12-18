//! The error type shared by commands, pipelines, and executable lookups.

use std::ffi::OsStr;
use std::fmt;
use std::io;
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
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The command text had no program name in it.
    EmptyCommand,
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
    /// A supervised output sink failed, or sinks were used where they are
    /// not supported.
    ///
    /// When raised by execution, `stage` indexes the pipeline stage whose
    /// stream was routed to the sink, so callers can attribute the failure
    /// to an exact stage even when several stages share a program name.
    Sink {
        /// Index of the pipeline stage that owned the sink.
        stage: usize,
        /// The program whose stream was routed to the sink.
        program: std::ffi::OsString,
        /// The stream (`stdout` or `stderr`) routed to the sink.
        stream: OutputStream,
        /// What the sink reported, or why sinks are unsupported here.
        source: io::Error,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyCommand => formatter.write_str("the command text has no program"),
            Self::Spawn { program, source } => {
                write!(formatter, "failed to start {}: {source}", display(program))
            }
            Self::Wait { program, source } => {
                write!(
                    formatter,
                    "failed to wait for {}: {source}",
                    display(program)
                )
            }
            Self::Terminated { program } => {
                write!(formatter, "{} was terminated by a signal", display(program))
            }
            Self::Failed {
                program,
                code,
                stderr,
            } => {
                let stderr = stderr.trim();
                if stderr.is_empty() {
                    write!(formatter, "{} failed with code {code}", display(program))
                } else {
                    write!(
                        formatter,
                        "{} failed with code {code}: {stderr}",
                        display(program)
                    )
                }
            }
            Self::NotFound { name } => write!(formatter, "executable not found: {name}"),
            Self::OutputTooLarge {
                program,
                stream,
                limit,
            } => write!(
                formatter,
                "{} {stream} exceeded the {limit}-byte limit",
                display(program)
            ),
            Self::TimedOut { program, duration } => {
                write!(
                    formatter,
                    "{} timed out after {duration:?}",
                    display(program)
                )
            }
            Self::Sink {
                program,
                stream,
                source,
                ..
            } => {
                write!(
                    formatter,
                    "{} {stream} sink failed: {source}",
                    display(program)
                )
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Spawn { source, .. } | Self::Wait { source, .. } | Self::Sink { source, .. } => {
                Some(source)
            }
            _ => None,
        }
    }
}

fn display(program: &OsStr) -> String {
    program.to_string_lossy().into_owned()
}
