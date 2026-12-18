//! Errors produced when rendering, parsing, or running a portable `.vrun` script.

use std::fmt;
use std::io;
use std::path::PathBuf;

/// An error returned while rendering, parsing, or running a script.
#[derive(Debug)]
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
    /// Template parsing or rendering failed.
    Template(String),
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
    /// Writing to a redirection sink failed.
    ///
    /// Carries the sink path assigned by this script layer alongside the
    /// full core error as its source, so the chain retains the path, the
    /// program and stream from the core sink error, and the underlying
    /// I/O cause.
    Sink {
        /// The redirection target that operated as the sink.
        path: PathBuf,
        /// The stream routed to the sink.
        stream: neotales_exec::OutputStream,
        /// The core execution error, carrying stage, program and cause.
        source: Box<neotales_exec::Error>,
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
            Self::Template(message) => write!(formatter, "template error: {message}"),
            Self::Env(message) => write!(formatter, "environment error: {message}"),
            Self::Exec(error) => fmt::Display::fmt(error, formatter),
            Self::Io {
                path: Some(path),
                source,
            } => write!(formatter, "I/O error on {}: {source}", path.display()),
            Self::Io { path: None, source } => write!(formatter, "I/O error: {source}"),
            Self::Sink {
                path,
                stream,
                source,
            } => write!(
                formatter,
                "sink error on {} ({stream}): {source}",
                path.display()
            ),
            Self::Builtin { name, message } => write!(formatter, "{name}: {message}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Exec(error) => Some(error),
            Self::Io { source, .. } => Some(source),
            Self::Sink { source, .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}

impl From<neotales_exec::Error> for Error {
    fn from(error: neotales_exec::Error) -> Self {
        Self::Exec(error)
    }
}
