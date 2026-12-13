//! Stream routing and policy shared by execution in the parent and pipeline stages.

use std::fs::File;
use std::io::{self, Cursor, PipeReader, PipeWriter, Read as _, Write as _};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::Error;

pub(crate) const INTERMEDIATE_LIMIT: usize = 16 * 1024 * 1024;
const ENVIRONMENT_LIMIT: usize = 16 * 1024 * 1024;
const WORKER_LIMIT: usize = 64;
const IO_CHUNK: usize = 8192;
const IO_TICK: Duration = Duration::from_millis(5);

pub(crate) struct Limits {
    start: Instant,
    timeout: Option<Duration>,
    iterations: AtomicUsize,
    environment: Budget,
    workers: Budget,
}

impl Limits {
    pub(crate) fn new(timeout: Option<Duration>, iterations: usize) -> Self {
        Self {
            start: Instant::now(),
            timeout,
            iterations: AtomicUsize::new(iterations),
            environment: Budget::new(ENVIRONMENT_LIMIT),
            workers: Budget::new(WORKER_LIMIT),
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

    pub(crate) fn reserve_environment(&self, bytes: usize) -> Result<Reservation, Error> {
        self.environment
            .reserve(bytes)
            .ok_or(Error::EnvironmentLimit)
    }

    pub(crate) fn reserve_workers(&self, count: usize) -> Result<Reservation, Error> {
        self.check()?;
        self.workers.reserve(count).ok_or(Error::WorkerLimit)
    }
}

#[derive(Clone)]
struct Budget {
    used: Arc<AtomicUsize>,
    max: usize,
}

impl Budget {
    fn new(max: usize) -> Self {
        Self {
            used: Arc::default(),
            max,
        }
    }

    fn reserve(&self, count: usize) -> Option<Reservation> {
        let mut reservation = Reservation {
            budget: self.clone(),
            count: 0,
        };
        reservation.resize(count).then_some(reservation)
    }
}

pub(crate) struct Reservation {
    budget: Budget,
    count: usize,
}

impl Reservation {
    pub(crate) fn count(&self) -> usize {
        self.count
    }

    pub(crate) fn resize(&mut self, count: usize) -> bool {
        let used = &self.budget.used;
        if let Some(delta) = count.checked_sub(self.count) {
            if delta != 0
                && used
                    .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                        used.checked_add(delta)
                            .filter(|total| *total <= self.budget.max)
                    })
                    .is_err()
            {
                return false;
            }
        } else {
            used.fetch_sub(self.count - count, Ordering::Relaxed);
        }
        self.count = count;
        true
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.budget.used.fetch_sub(self.count, Ordering::Relaxed);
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
            Self::Inherit if limits.timeout.is_some() => return Err(Error::BoundedInheritedStdin),
            Self::Inherit => Box::new(io::stdin()),
            Self::File(file) => Box::new(file.try_clone().map_err(io_error)?),
            Self::Pipe(reader) => Box::new(DeadlineReader {
                reader: reader.try_clone().map_err(io_error)?,
                limits,
            }),
            Self::Bytes(cursor) => Box::new(SharedCursor(Arc::clone(cursor))),
        })
    }

    pub(crate) fn stdio(&self, limits: &Arc<Limits>) -> Result<(Stdio, Option<PipeWorker>), Error> {
        let stdio = match self {
            Self::Null => Stdio::null(),
            Self::Inherit => Stdio::inherit(),
            Self::File(file) => Stdio::from(file.try_clone().map_err(io_error)?),
            Self::Pipe(reader) => Stdio::from(reader.try_clone().map_err(io_error)?),
            Self::Bytes(bytes) => {
                let (reader, mut writer) = io::pipe().map_err(io_error)?;
                nonblocking_writer(&writer).map_err(io_error)?;
                let mut source = SharedCursor(Arc::clone(bytes));
                let worker = PipeWorker::spawn(limits, move |limits, stop| {
                    let mut chunk = [0; IO_CHUNK];
                    while !stop.load(Ordering::Relaxed) {
                        limits.check()?;
                        let n = source.read(&mut chunk).map_err(io_error)?;
                        if n == 0 {
                            break;
                        }
                        let mut pending = &chunk[..n];
                        while !pending.is_empty() && !stop.load(Ordering::Relaxed) {
                            limits.check()?;
                            match writer.write(pending) {
                                Ok(0) => pause(limits)?,
                                Ok(n) => pending = &pending[n..],
                                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                                    pause(limits)?;
                                }
                                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                                Err(err) if err.kind() == io::ErrorKind::BrokenPipe => {
                                    return Ok(());
                                }
                                Err(err) => return Err(io_error(err)),
                            }
                        }
                    }
                    Ok(())
                })?;
                return Ok((Stdio::from(reader), Some(worker)));
            }
        };
        Ok((stdio, None))
    }
}

fn pause(limits: &Limits) -> Result<(), Error> {
    thread::sleep(limits.remaining()?.unwrap_or(IO_TICK).min(IO_TICK));
    Ok(())
}

#[cfg(unix)]
fn nonblocking_writer(writer: &PipeWriter) -> io::Result<()> {
    use nix::fcntl::{FcntlArg, OFlag, fcntl};
    let flags = OFlag::from_bits_retain(fcntl(writer, FcntlArg::F_GETFL)?);
    fcntl(writer, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
    Ok(())
}

#[cfg(windows)]
fn nonblocking_writer(writer: &PipeWriter) -> io::Result<()> {
    use win_pipes_sys::{PipeMode, PipeStateUpdate, set_named_pipe_handle_state};
    set_named_pipe_handle_state(
        writer,
        &PipeStateUpdate {
            mode: Some(PipeMode::NOWAIT),
            ..PipeStateUpdate::default()
        },
    )
}

#[cfg(not(any(unix, windows)))]
fn nonblocking_writer(_writer: &PipeWriter) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

pub(crate) struct PipeWorker {
    stop: Arc<AtomicBool>,
    job: Option<thread::JoinHandle<Result<(), Error>>>,
}

impl PipeWorker {
    fn spawn(
        limits: &Arc<Limits>,
        run: impl FnOnce(&Limits, &AtomicBool) -> Result<(), Error> + Send + 'static,
    ) -> Result<Self, Error> {
        let reservation = limits.reserve_workers(1)?;
        let limits = Arc::clone(limits);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let job = thread::Builder::new()
            .spawn(move || {
                let _reservation = reservation;
                run(&limits, &stopped)
            })
            .map_err(io_error)?;
        Ok(Self {
            stop,
            job: Some(job),
        })
    }

    pub(crate) fn finish(mut self, cancel: bool) -> Result<(), Error> {
        if cancel {
            self.stop.store(true, Ordering::Relaxed);
        }
        self.join()
    }

    fn join(&mut self) -> Result<(), Error> {
        self.job.take().map_or(Ok(()), |job| {
            job.join()
                .unwrap_or_else(|_| Err(io_error(io::Error::other("pipe worker stopped"))))
        })
    }
}

impl Drop for PipeWorker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.join();
    }
}

struct DeadlineReader<'a> {
    reader: PipeReader,
    limits: &'a Limits,
}

impl io::Read for DeadlineReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        read_pipe(&mut self.reader, buf, self.limits, None).map_err(|err| match err {
            Error::Io { source, .. } => source,
            Error::Timeout => io::ErrorKind::TimedOut.into(),
            _ => io::Error::other("pipe read failed"),
        })
    }
}

fn read_pipe(
    reader: &mut PipeReader,
    buf: &mut [u8],
    limits: &Limits,
    stop: Option<&AtomicBool>,
) -> Result<usize, Error> {
    loop {
        if buf.is_empty() || stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
            return Ok(0);
        }
        let mut wait = limits.remaining()?;
        if stop.is_some() {
            wait = Some(wait.unwrap_or(IO_TICK).min(IO_TICK));
        }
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
            buffer: Mutex::default(),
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

    pub(crate) fn take(&self) -> Result<Captured, Error> {
        match self {
            Self::Capture(capture) => Ok(std::mem::take(
                &mut *capture.buffer.lock().map_err(poisoned).map_err(io_error)?,
            )),
            _ => Ok(Captured::default()),
        }
    }

    pub(crate) fn write_captured(&self, bytes: &[u8], truncated: bool) -> Result<(), Error> {
        self.write(bytes)?;
        if truncated && let Self::Capture(capture) = self {
            capture
                .buffer
                .lock()
                .map_err(poisoned)
                .map_err(io_error)?
                .truncated = true;
        }
        Ok(())
    }

    pub(crate) fn capture_pipe(
        &self,
        limits: &Arc<Limits>,
    ) -> Result<(PipeWriter, PipeWorker), Error> {
        let (mut reader, writer) = io::pipe().map_err(io_error)?;
        let sink = self.clone();
        let worker = PipeWorker::spawn(limits, move |limits, stop| {
            let mut buf = [0; IO_CHUNK];
            loop {
                let n = read_pipe(&mut reader, &mut buf, limits, Some(stop))?;
                if n == 0 {
                    return Ok(());
                }
                sink.write(&buf[..n])?;
            }
        })?;
        Ok((writer, worker))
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
    buffer: Mutex<Captured>,
    cap: Option<usize>,
    intermediate: bool,
}

#[derive(Default)]
pub(crate) struct Captured {
    pub(crate) bytes: Vec<u8>,
    pub(crate) truncated: bool,
}

impl Capture {
    fn write(&self, bytes: &[u8]) -> Result<(), Error> {
        let mut buffer = self.buffer.lock().map_err(poisoned).map_err(io_error)?;
        let count = bytes.len().min(
            self.cap
                .map_or(usize::MAX, |cap| cap.saturating_sub(buffer.bytes.len())),
        );
        if count < bytes.len() {
            if self.intermediate {
                return Err(Error::IntermediateLimit);
            }
            buffer.truncated = true;
        }
        buffer.bytes.extend_from_slice(&bytes[..count]);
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

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;

    // Exercise writer cancellation independent of OS process termination: the read end
    // deliberately remains open, and no consumer can make room in the full pipe.
    #[test]
    fn joins_materialized_writer_at_deadline_with_reader_still_open() {
        let input = Input::bytes(vec![b'x'; 1024 * 1024]).unwrap();
        let limits = Arc::new(Limits::new(Some(Duration::from_millis(100)), 0));
        let (read, writer) = input.stdio(&limits).unwrap();
        let (done, finished) = std::sync::mpsc::channel();
        let closer = thread::spawn(move || {
            let result = finished.recv_timeout(Duration::from_secs(2));
            drop(read);
            result
        });
        let result = writer.unwrap().finish(false);
        let _ = done.send(());
        closer
            .join()
            .unwrap()
            .expect("writer waited for the pipe reader to close");
        assert!(matches!(result, Err(Error::Timeout)));
        assert!(limits.workers.reserve(WORKER_LIMIT).is_some());
    }
}
