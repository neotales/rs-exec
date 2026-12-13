//! Errors produced when parsing or running a portable `.vrun` script.

use std::fmt;
use std::io;
use std::path::PathBuf;

use crate::arithmetic::ArithmeticError;

/// An error returned while parsing or running a script.
#[non_exhaustive]
pub enum Error {
    /// A syntax error in the script source.
    Parse {
        /// 1-based line number where the error occurred.
        line: usize,
        /// 1-based column number where the error occurred.
        column: usize,
        /// Description of the syntax problem.
        message: String,
    },
    /// Checked integer arithmetic failed at the given source position.
    Arithmetic(ArithmeticError),
    /// A script tried to write or remove a read-only runtime variable.
    ReadOnlyVariable,
    /// The script-wide loop body entry budget was exhausted.
    LoopLimit,
    /// The script-wide time budget expired.
    Timeout,
    /// An intermediate value, input, or capture exceeded the transport budget.
    IntermediateLimit,
    /// Live interpreter environment entries exceeded the shared byte budget.
    EnvironmentLimit,
    /// The pipeline or its concurrent workers exceeded the execution budget.
    WorkerLimit,
    /// A fallback utility tried to read inherited standard input with a deadline in force.
    BoundedInheritedStdin,
    /// Environment variable expansion or parsing failed.
    Env(String),
    /// An external command or pipeline failed to spawn, wait, or exited abnormally.
    Exec(neotales_exec::Error),
    /// A filesystem or I/O operation failed.
    Io {
        /// The path involved, if any.
        path: Option<PathBuf>,
        /// The underlying I/O error.
        source: io::Error,
    },
    /// A builtin command (`export`, `dotenv`, `unset`, `cd`, `pwd`, `cwd`, `pushd`, `popd`,
    /// `exit`) received invalid arguments or failed.
    Builtin {
        /// Name of the builtin command.
        name: String,
        /// Reason the builtin failed.
        message: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse {
                line,
                column,
                message,
            } => write!(formatter, "parse error at {line}:{column}: {message}"),
            Self::Arithmetic(error) => write!(
                formatter,
                "arithmetic error at {}:{}: {:?}",
                error.span.line, error.span.column, error.kind
            ),
            Self::ReadOnlyVariable => formatter.write_str("read-only runtime variable"),
            Self::LoopLimit => formatter.write_str("script loop iteration limit exceeded"),
            Self::Timeout => formatter.write_str("script deadline expired"),
            Self::IntermediateLimit => {
                formatter.write_str("script intermediate byte limit exceeded")
            }
            Self::EnvironmentLimit => {
                formatter.write_str("script live environment byte limit exceeded")
            }
            Self::WorkerLimit => formatter.write_str("script pipeline worker limit exceeded"),
            Self::BoundedInheritedStdin => formatter.write_str(
                "fallback cannot read inherited stdin with a deadline; supply redirected input",
            ),
            Self::Env(message) => write!(formatter, "environment error: {message}"),
            Self::Exec(error) => fmt::Display::fmt(error, formatter),
            Self::Io { source, .. } => write!(formatter, "I/O error ({:?})", source.kind()),
            Self::Builtin { name, message } => write!(formatter, "{name}: {message}"),
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Error({self})")
    }
}

impl From<ArithmeticError> for Error {
    fn from(error: ArithmeticError) -> Self {
        Self::Arithmetic(error)
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Exec(error) => Some(error),
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<neotales_exec::Error> for Error {
    fn from(error: neotales_exec::Error) -> Self {
        Self::Exec(error)
    }
}
