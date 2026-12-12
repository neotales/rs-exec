//! Captured output from one process or a whole pipeline.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::process::ExitStatus;
use std::time::SystemTime;

use crate::error::Error;

/// A borrowed view of one process in a command or pipeline.
///
/// The final stage borrows from the top-level [`Output`] buffers.
#[derive(Clone, Copy)]
#[non_exhaustive]
pub struct Stage<'a> {
    /// The program as the caller set it.
    pub program: &'a OsStr,
    /// The arguments, in order.
    pub args: &'a [OsString],
    /// The exit status reported by the operating system.
    pub status: ExitStatus,
    /// The exit code of this stage.
    ///
    /// A stage killed by a signal reports `128` plus the signal number, the way a shell does. Only
    /// the last stage decides whether [`Output::is_ok`] is true.
    pub code: i32,
    /// The bytes this stage wrote to stdout that were captured.
    ///
    /// A middle stage of a pipeline hands its stdout to the next stage, so this is empty there.
    pub stdout: &'a [u8],
    /// The bytes this stage wrote to stderr that were captured.
    pub stderr: &'a [u8],
    /// Whether `stdout` exceeded the configured output limit and was truncated.
    pub stdout_truncated: bool,
    /// Whether `stderr` exceeded the configured output limit and was truncated.
    pub stderr_truncated: bool,
}

impl fmt::Debug for Stage<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Stage")
            .field("argument_count", &self.args.len())
            .field("status", &self.status)
            .field("code", &self.code)
            .field("stdout_len", &self.stdout.len())
            .field("stderr_len", &self.stderr.len())
            .field("stdout_truncated", &self.stdout_truncated)
            .field("stderr_truncated", &self.stderr_truncated)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub(crate) struct EarlierStage {
    pub(crate) program: OsString,
    pub(crate) args: Vec<OsString>,
    pub(crate) status: ExitStatus,
    pub(crate) code: i32,
    pub(crate) stderr: Vec<u8>,
    pub(crate) stderr_truncated: bool,
}

impl EarlierStage {
    fn view(&self) -> Stage<'_> {
        Stage {
            program: &self.program,
            args: &self.args,
            status: self.status,
            code: self.code,
            stdout: &[],
            stderr: &self.stderr,
            stdout_truncated: false,
            stderr_truncated: self.stderr_truncated,
        }
    }
}

/// What a command or pipeline produced.
///
/// The top-level fields describe the last stage; every stage is also in [`Output::stages`]. A
/// non-zero exit is data: [`Output::is_ok`] reports it and [`Output::to_error`] turns it into an
/// [`Error`] when the caller wants one.
#[derive(Clone)]
#[non_exhaustive]
pub struct Output {
    /// Bytes the last stage wrote to stdout, empty when stdout was inherited or discarded.
    pub stdout: Vec<u8>,
    /// Bytes the last stage wrote to stderr, empty when stderr was inherited or discarded.
    pub stderr: Vec<u8>,
    /// Whether the last stage's `stdout` exceeded the configured output limit and was truncated.
    pub stdout_truncated: bool,
    /// Whether the last stage's `stderr` exceeded the configured output limit and was truncated.
    pub stderr_truncated: bool,
    /// The exit status reported by the operating system for the last stage.
    pub status: ExitStatus,
    /// The exit code of the last stage.
    pub code: i32,
    /// The program of the last stage, as the caller set it.
    pub program: OsString,
    /// The arguments of the last stage, in order.
    pub args: Vec<OsString>,
    /// When the first process was ready to start.
    pub started_at: SystemTime,
    /// When the last process had been waited for.
    pub ended_at: SystemTime,
    pub(crate) earlier_stages: Vec<EarlierStage>,
}

impl fmt::Debug for Output {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Output")
            .field("last_stage", &self.last_stage())
            .field("stage_count", &self.stage_count())
            .field("started_at", &self.started_at)
            .field("ended_at", &self.ended_at)
            .finish_non_exhaustive()
    }
}

impl Output {
    /// The number of stages, including the final stage. A single command has one.
    #[must_use]
    pub fn stage_count(&self) -> usize {
        self.earlier_stages.len() + 1
    }

    /// Visits every stage in pipeline order, with the final stage borrowing the top-level fields.
    pub fn stages(&self) -> impl ExactSizeIterator<Item = Stage<'_>> + DoubleEndedIterator + '_ {
        (0..self.stage_count()).map(|index| self.stage_at(index))
    }

    /// Looks up a stage by its zero-based index.
    #[must_use]
    pub fn stage(&self, index: usize) -> Option<Stage<'_>> {
        (index < self.stage_count()).then(|| self.stage_at(index))
    }

    fn stage_at(&self, index: usize) -> Stage<'_> {
        self.earlier_stages
            .get(index)
            .map_or_else(|| self.last_stage(), EarlierStage::view)
    }

    /// Borrows the final stage, including the owned top-level stdout and stderr buffers.
    #[must_use]
    pub fn last_stage(&self) -> Stage<'_> {
        Stage {
            program: &self.program,
            args: &self.args,
            status: self.status,
            code: self.code,
            stdout: &self.stdout,
            stderr: &self.stderr,
            stdout_truncated: self.stdout_truncated,
            stderr_truncated: self.stderr_truncated,
        }
    }

    /// Standard output as text, with invalid UTF-8 replaced.
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// Standard error as text, with invalid UTF-8 replaced.
    #[must_use]
    pub fn error_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }

    /// Whether the last stage exited successfully (`status.success()` / exit code `0`).
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.status.success()
    }

    /// Turns a non-zero exit into an error naming the program and carrying its stderr.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Failed`] when [`Output::is_ok`] is false.
    pub fn to_error(&self) -> Result<(), Error> {
        if self.is_ok() {
            return Ok(());
        }
        Err(Error::Failed {
            program: self.program.clone(),
            code: self.code,
            stderr: self.error_text(),
        })
    }

    /// Standard output split into lines.
    ///
    /// Lines end at `\n` and at `\r\n`; the `\r` is not part of the line. A trailing newline does
    /// not produce a final empty line, and empty output has no lines.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        split_lines(&self.stdout)
    }

    /// Standard error split into lines, using the same rules as [`Output::lines`].
    #[must_use]
    pub fn error_lines(&self) -> Vec<String> {
        split_lines(&self.stderr)
    }
}

fn split_lines(bytes: &[u8]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            lines.push(line(&bytes[start..index]));
            start = index + 1;
        }
    }
    if start < bytes.len() {
        lines.push(line(&bytes[start..]));
    }
    lines
}

fn line(bytes: &[u8]) -> String {
    let bytes = match bytes.last() {
        Some(b'\r') => &bytes[..bytes.len() - 1],
        _ => bytes,
    };
    String::from_utf8_lossy(bytes).into_owned()
}
