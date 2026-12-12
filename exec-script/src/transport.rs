//! Stream routing and policy shared by execution in the parent and pipeline stages.

use std::fs::File;
use std::io::{self, Cursor, PipeReader, PipeWriter, Read as _, Write as _};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::Error;

pub(crate) const INTERMEDIATE_LIMIT: usize = 16 * 1024 * 1024;
const IO_CHUNK: usize = 8192;

pub(crate) struct Limits {
    start: Instant,
    timeout: Option<Duration>,
    iterations: AtomicUsize,
}

impl Limits {
    pub(crate) fn new(timeout: Option<Duration>, iterations: usize) -> Self {
        Self {
            start: Instant::now(),
            timeout,
            iterations: AtomicUsize::new(iterations),
        }
    }

    pub(crate) fn remaining(&self) -> Result<Option<Duration>, Error> {
        self.timeout
            .map(|timeout| {
                timeout
                    .checked_sub(self.start.elapsed())
                    .filter(|rest| !rest.is_zero())
                    .ok_or(Error::Timeout)
            })
            .transpose()
    }

    pub(crate) fn check(&self) -> Result<(), Error> {
        self.remaining().map(|_| ())
    }

    pub(crate) fn enter_loop(&self) -> Result<(), Error> {
        self.check()?;
        self.iterations
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                left.checked_sub(1)
            })
            .map(|_| ())
            .map_err(|_| Error::LoopLimit)
    }
}

#[derive(Clone)]
pub(crate) enum Input {
    Null,
    Inherit,
    File(Arc<File>),
    Pipe(Arc<PipeReader>),
    Bytes(Arc<Mutex<Cursor<Vec<u8>>>>),
}

impl Input {
    pub(crate) fn bytes(bytes: Vec<u8>) -> Result<Self, Error> {
        if bytes.len() > INTERMEDIATE_LIMIT {
            return Err(Error::IntermediateLimit);
        }
        Ok(Self::Bytes(Arc::new(Mutex::new(Cursor::new(bytes)))))
    }

    pub(crate) fn reader<'a>(
        &self,
        limits: &'a Limits,
    ) -> Result<Box<dyn io::Read + Send + 'a>, Error> {
        Ok(match self {
            Self::Null => Box::new(io::empty()),
            Self::Inherit => Box::new(io::stdin()),
            Self::File(file) => Box::new(file.try_clone().map_err(io_error)?),
            Self::Pipe(reader) => Box::new(DeadlineReader {
                reader: reader.try_clone().map_err(io_error)?,
                limits,
            }),
            Self::Bytes(cursor) => Box::new(SharedCursor(Arc::clone(cursor))),
        })
    }

    pub(crate) fn stdio(&self, limits: &Arc<Limits>) -> Result<Stdio, Error> {
        Ok(match self {
            Self::Null => Stdio::null(),
            Self::Inherit => Stdio::inherit(),
            Self::File(file) => Stdio::from(file.try_clone().map_err(io_error)?),
            Self::Pipe(reader) => Stdio::from(reader.try_clone().map_err(io_error)?),
            Self::Bytes(bytes) => {
                let (reader, mut writer) = io::pipe().map_err(io_error)?;
                let mut source = SharedCursor(Arc::clone(bytes));
                let limits = Arc::clone(limits);
                // Closing the read end wakes the writer if the child exits without reading.
                thread::Builder::new()
                    .spawn(move || {
                        let mut chunk = [0; IO_CHUNK];
                        while limits.check().is_ok() {
                            match source.read(&mut chunk) {
                                Ok(0) | Err(_) => break,
                                Ok(n) if writer.write_all(&chunk[..n]).is_err() => break,
                                Ok(_) => {}
                            }
                        }
                    })
                    .map_err(io_error)?;
                Stdio::from(reader)
            }
        })
    }
}

struct DeadlineReader<'a> {
    reader: PipeReader,
    limits: &'a Limits,
}

impl io::Read for DeadlineReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        read_pipe(&mut self.reader, buf, self.limits).map_err(|err| match err {
            Error::Io { source, .. } => source,
            Error::Timeout => io::ErrorKind::TimedOut.into(),
            _ => io::Error::other("pipe read failed"),
        })
    }
}

pub(crate) fn read_pipe(
    reader: &mut PipeReader,
    buf: &mut [u8],
    limits: &Limits,
) -> Result<usize, Error> {
    loop {
        let wait = limits.remaining()?;
        if let Some(wait) = wait {
            match pipe_ready(reader, buf.len(), wait) {
                Ok(Some(0)) => return Ok(0),
                Ok(Some(n)) => match reader.read(&mut buf[..n]) {
                    Ok(n) => return Ok(n),
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                    Err(err) => return Err(io_error(err)),
                },
                Ok(None) => {}
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(io_error(err)),
            }
        } else {
            match reader.read(buf) {
                Ok(n) => return Ok(n),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(io_error(err)),
            }
        }
    }
}

#[cfg(unix)]
fn pipe_ready(reader: &PipeReader, count: usize, wait: Duration) -> io::Result<Option<usize>> {
    use nix::poll::{PollFd, PollFlags, poll};
    use std::os::fd::AsFd as _;
    let mut fds = [PollFd::new(reader.as_fd(), PollFlags::POLLIN)];
    let millis = u16::try_from(wait.as_millis().clamp(1, 20)).expect("clamped to u16");
    poll(&mut fds, millis)
        .map(|ready| (ready != 0).then_some(count))
        .map_err(Into::into)
}

#[cfg(windows)]
fn pipe_ready(reader: &PipeReader, count: usize, wait: Duration) -> io::Result<Option<usize>> {
    match win_pipes_sys::peek_named_pipe(reader, None) {
        Ok(info) if info.total_bytes_available == 0 => {
            thread::sleep(wait.min(Duration::from_millis(5)));
            Ok(None)
        }
        Ok(info) => Ok(Some(count.min(info.total_bytes_available as usize))),
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(Some(0)),
        Err(err) => Err(err),
    }
}

#[cfg(not(any(unix, windows)))]
fn pipe_ready(_reader: &PipeReader, count: usize, _wait: Duration) -> io::Result<Option<usize>> {
    Ok(Some(count))
}

struct SharedCursor(Arc<Mutex<Cursor<Vec<u8>>>>);

impl io::Read for SharedCursor {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.lock().map_err(poisoned)?.read(buf)
    }
}

#[derive(Clone)]
pub(crate) enum Sink {
    Null,
    Stdout,
    Stderr,
    File(Arc<File>),
    Pipe(Arc<PipeWriter>),
    Capture(Arc<Capture>),
}

impl Sink {
    pub(crate) fn capture(cap: Option<usize>, intermediate: bool) -> Self {
        Self::Capture(Arc::new(Capture {
            bytes: Mutex::default(),
            cap,
            intermediate,
        }))
    }

    pub(crate) fn write(&self, bytes: &[u8]) -> Result<(), Error> {
        match self {
            Self::Null => Ok(()),
            Self::Stdout => io::stdout().lock().write_all(bytes).map_err(io_error),
            Self::Stderr => io::stderr().lock().write_all(bytes).map_err(io_error),
            Self::File(file) => (&**file).write_all(bytes).map_err(io_error),
            Self::Pipe(writer) => (&**writer).write_all(bytes).map_err(io_error),
            Self::Capture(capture) => capture.write(bytes),
        }
    }

    pub(crate) fn take(&self) -> Result<Vec<u8>, Error> {
        match self {
            Self::Capture(capture) => Ok(std::mem::take(
                &mut *capture.bytes.lock().map_err(poisoned).map_err(io_error)?,
            )),
            _ => Ok(Vec::new()),
        }
    }

    pub(crate) fn stdio(&self) -> Result<Stdio, Error> {
        Ok(match self {
            Self::Null => Stdio::null(),
            Self::Stdout => inherited_stdout()?,
            Self::Stderr => Stdio::inherit(),
            Self::File(file) => Stdio::from(file.try_clone().map_err(io_error)?),
            Self::Pipe(writer) => Stdio::from(writer.try_clone().map_err(io_error)?),
            Self::Capture(_) => Stdio::piped(),
        })
    }

    pub(crate) fn same_capture(&self, other: &Self) -> bool {
        matches!((self, other), (Self::Capture(a), Self::Capture(b)) if Arc::ptr_eq(a, b))
    }

    pub(crate) fn capture_policy(&self) -> Option<(Option<usize>, bool)> {
        match self {
            Self::Capture(value) => Some((value.cap, value.intermediate)),
            _ => None,
        }
    }
}

#[cfg(unix)]
fn inherited_stdout() -> Result<Stdio, Error> {
    use std::os::fd::AsFd as _;
    io::stdout()
        .as_fd()
        .try_clone_to_owned()
        .map(Stdio::from)
        .map_err(io_error)
}

#[cfg(windows)]
fn inherited_stdout() -> Result<Stdio, Error> {
    use std::os::windows::io::AsHandle as _;
    io::stdout()
        .as_handle()
        .try_clone_to_owned()
        .map(Stdio::from)
        .map_err(io_error)
}

#[cfg(not(any(unix, windows)))]
fn inherited_stdout() -> Result<Stdio, Error> {
    Ok(Stdio::inherit())
}

pub(crate) struct Capture {
    bytes: Mutex<Vec<u8>>,
    cap: Option<usize>,
    intermediate: bool,
}

impl Capture {
    fn write(&self, bytes: &[u8]) -> Result<(), Error> {
        let mut buffer = self.bytes.lock().map_err(poisoned).map_err(io_error)?;
        let count = bytes.len().min(
            self.cap
                .map_or(usize::MAX, |cap| cap.saturating_sub(buffer.len())),
        );
        if count < bytes.len() && self.intermediate {
            return Err(Error::IntermediateLimit);
        }
        buffer.extend_from_slice(&bytes[..count]);
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct Routes {
    pub(crate) input: Input,
    pub(crate) out: Sink,
    pub(crate) err: Sink,
}

pub(crate) fn io_error(source: io::Error) -> Error {
    if source.kind() == io::ErrorKind::TimedOut {
        Error::Timeout
    } else {
        Error::Io { path: None, source }
    }
}

fn poisoned<T>(_: std::sync::PoisonError<T>) -> io::Error {
    io::Error::other("stream unavailable")
}

pub(crate) fn read_bounded(
    mut source: impl io::Read,
    cap: usize,
    limits: &Limits,
) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    let mut chunk = [0; IO_CHUNK];
    loop {
        limits.check()?;
        match source.read(&mut chunk) {
            Ok(0) => return Ok(bytes),
            Ok(n) if n <= cap.saturating_sub(bytes.len()) => bytes.extend_from_slice(&chunk[..n]),
            Ok(_) => return Err(Error::IntermediateLimit),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(io_error(err)),
        }
    }
}
