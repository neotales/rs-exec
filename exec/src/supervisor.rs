//! Owns all live children and reader threads, including on unwind during startup.

use std::io::{self, Read};
use std::process::{Child, Command as ProcessCommand, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use process_wrap::std::{ChildWrapper, CommandWrap};

use crate::command::Command;
use crate::defaults::{CaptureConfig, CommandDefaults, OutputLimitPolicy};
use crate::error::{Error, OutputStream};

const RESOLUTION: Duration = Duration::from_millis(2);
const CLEANUP_GRACE: Duration = Duration::from_millis(250);

enum ChildProcess {
    Plain(Child),
    Wrapped(Box<dyn ChildWrapper>),
}

impl ChildProcess {
    fn spawn(mut command: ProcessCommand, isolate: bool) -> io::Result<Self> {
        if !isolate {
            return command.spawn().map(Self::Plain);
        }
        let mut wrapped = CommandWrap::from(command);
        #[cfg(unix)]
        wrapped.wrap(process_wrap::std::ProcessGroup::leader());
        #[cfg(windows)]
        wrapped.wrap(process_wrap::std::JobObject);
        wrapped.spawn().map(Self::Wrapped)
    }

    fn child(&mut self) -> &mut dyn ChildWrapper {
        match self {
            Self::Plain(child) => child,
            Self::Wrapped(child) => child.as_mut(),
        }
    }
}

#[derive(Default)]
pub(crate) struct Capture {
    pub(crate) bytes: Vec<u8>,
    pub(crate) truncated: bool,
}

enum ReaderError {
    Io(io::Error),
    Overflow(usize),
}

type Worker = JoinHandle<Result<Capture, ReaderError>>;

#[derive(Default)]
struct Reader {
    worker: Option<Worker>,
    capture: Capture,
}

impl Reader {
    fn collect(&mut self, stage: &Command, stream: OutputStream) -> Result<(), Error> {
        if !self.worker.as_ref().is_some_and(JoinHandle::is_finished) {
            return Ok(());
        }
        let result = self.worker.take().expect("worker is finished").join();
        let program = || stage.get_program().to_os_string();
        self.capture = match result {
            Ok(Ok(capture)) => capture,
            Ok(Err(ReaderError::Overflow(limit))) => {
                return Err(Error::OutputTooLarge {
                    program: program(),
                    stream,
                    limit,
                });
            }
            Ok(Err(ReaderError::Io(source))) => {
                return Err(Error::Capture {
                    program: program(),
                    stream,
                    source,
                });
            }
            Err(_) => {
                return Err(Error::Capture {
                    program: program(),
                    stream,
                    source: io::Error::other("pipe reader panicked"),
                });
            }
        };
        Ok(())
    }

    fn stop_if_finished(&mut self) -> bool {
        if self.worker.as_ref().is_some_and(JoinHandle::is_finished) {
            let _ = self.worker.take().expect("worker is finished").join();
        }
        self.worker.is_none()
    }
}

struct ChildStage {
    process: ChildProcess,
    status: Option<ExitStatus>,
    stdout: Reader,
    stderr: Reader,
    signalled: bool,
    signal_failed: bool,
}

impl ChildStage {
    fn ready(&self) -> bool {
        self.status.is_some() && self.stdout.worker.is_none() && self.stderr.worker.is_none()
    }

    fn signal(&mut self) {
        if self.signalled {
            return;
        }
        // Even a reaped group leader may have descendants holding pipe handles. On Windows
        // terminate the entire job explicitly: the std process-wrap job does not kill on close.
        let wrapped = matches!(self.process, ChildProcess::Wrapped(_));
        if self.status.is_some() && !wrapped {
            self.signalled = true;
            return;
        }
        let result = self.process.child().start_kill();
        #[cfg(target_vendor = "apple")]
        let result = {
            let mut result = result;
            let is_eperm = |result: &io::Result<()>| {
                result.as_ref().is_err_and(|error| {
                    error.raw_os_error() == Some(nix::errno::Errno::EPERM as i32)
                })
            };
            if wrapped && is_eperm(&result) {
                // XNU can return EPERM while a group exists but its members are exiting,
                // zombies, or not yet signalable. Reaping the leader may help immediately.
                if self.status.is_none() {
                    self.status = self.process.child().try_wait().ok().flatten();
                    if self.status.is_some() {
                        result = self.process.child().start_kill();
                    }
                }
                if is_eperm(&result) {
                    // Leave the signal pending so stop retries it within CLEANUP_GRACE.
                    return;
                }
            }
            result
        };
        record_signal(result, &mut self.signalled, &mut self.signal_failed);
    }
}

fn record_signal(result: io::Result<()>, signalled: &mut bool, failed: &mut bool) {
    match result {
        Ok(()) => *signalled = true,
        // A reader can report overflow after try_wait has reaped the group leader.
        // ESRCH means the group is already gone, not that termination failed.
        #[cfg(unix)]
        Err(error) if error.raw_os_error() == Some(nix::errno::Errno::ESRCH as i32) => {
            *signalled = true;
        }
        Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
        Err(_) => {
            *signalled = true;
            *failed = true;
        }
    }
}

pub(crate) struct FinishedStage {
    pub(crate) status: ExitStatus,
    pub(crate) stdout: Capture,
    pub(crate) stderr: Capture,
}

pub(crate) struct Supervisor {
    children: Vec<ChildStage>,
    config: CommandDefaults,
    started: Instant,
    cancelled: Arc<AtomicBool>,
    discard_capture: bool,
    armed: bool,
}

impl Supervisor {
    pub(crate) fn new(
        count: usize,
        config: CommandDefaults,
        started: Instant,
        discard_capture: bool,
    ) -> Self {
        Self {
            children: Vec::with_capacity(count),
            config,
            started,
            cancelled: Arc::new(AtomicBool::new(false)),
            discard_capture,
            armed: true,
        }
    }

    pub(crate) fn check(&mut self, stages: &[Command], current: usize) -> Result<(), Error> {
        if let Some(duration) = self.config.get_timeout()
            && self.started.elapsed() >= duration
        {
            return Err(Error::TimedOut {
                program: stages[current].get_program().to_os_string(),
                duration,
            });
        }
        for (child, stage) in self.children.iter_mut().zip(stages) {
            child.stdout.collect(stage, OutputStream::Stdout)?;
            child.stderr.collect(stage, OutputStream::Stderr)?;
        }
        Ok(())
    }

    pub(crate) fn spawn(
        &mut self,
        mut command: ProcessCommand,
        stage: &Command,
        last: bool,
        merge: bool,
        [stdout_capture, stderr_capture]: [CaptureConfig; 2],
    ) -> Result<Option<Stdio>, Error> {
        let abort = !self.discard_capture && (stdout_capture.aborts() || stderr_capture.aborts());
        let isolate =
            self.config.get_isolate_process_tree() || self.config.get_timeout().is_some() || abort;
        let program = || stage.get_program().to_os_string();
        let capture_error = |stream| {
            move |source| Error::Capture {
                program: program(),
                stream,
                source,
            }
        };
        let merged = if merge {
            let map_error = capture_error(OutputStream::Stdout);
            let (reader, writer) = io::pipe().map_err(map_error)?;
            command
                .stdout(writer.try_clone().map_err(map_error)?)
                .stderr(writer);
            Some(reader)
        } else {
            None
        };
        let process = ChildProcess::spawn(command, isolate).map_err(|source| Error::Spawn {
            program: program(),
            source,
        })?;
        // Register the process before closing I/O or creating any worker.
        self.children.push(ChildStage {
            process,
            status: None,
            stdout: Reader::default(),
            stderr: Reader::default(),
            signalled: false,
            signal_failed: false,
        });
        let child_stage = self.children.last_mut().expect("child just registered");
        let child = child_stage.process.child();
        drop(child.stdin().take());
        let stdout = child.stdout().take();
        let stderr = child.stderr().take();
        let read_config = |capture: CaptureConfig| ReadConfig {
            limit: capture.limit,
            policy: capture.policy,
            discard: self.discard_capture,
        };
        if let Some(stderr) = stderr {
            child_stage.stderr.worker = Some(
                spawn_reader(stderr, read_config(stderr_capture), &self.cancelled)
                    .map_err(capture_error(OutputStream::Stderr))?,
            );
        }
        if !last {
            return Ok(merged.map(Stdio::from).or_else(|| stdout.map(Stdio::from)));
        }
        let config = read_config(stdout_capture);
        if let Some(reader) = merged {
            child_stage.stdout.worker = Some(
                spawn_reader(reader, config, &self.cancelled)
                    .map_err(capture_error(OutputStream::Stdout))?,
            );
        } else if let Some(stdout) = stdout {
            child_stage.stdout.worker = Some(
                spawn_reader(stdout, config, &self.cancelled)
                    .map_err(capture_error(OutputStream::Stdout))?,
            );
        }
        Ok(None)
    }

    pub(crate) fn wait(&mut self, stages: &[Command]) -> Result<Vec<FinishedStage>, Error> {
        // Check fast commands promptly, then back off for long-running processes.
        let mut interval = Duration::from_micros(100);
        loop {
            let pending = self.children.iter().position(|child| !child.ready());
            self.check(stages, pending.unwrap_or(stages.len() - 1))?;
            for (child, stage) in self.children.iter_mut().zip(stages) {
                if child.status.is_none() {
                    match child.process.child().try_wait() {
                        Ok(status) => child.status = status,
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
                        Err(source) => {
                            return Err(Error::Wait {
                                program: stage.get_program().to_os_string(),
                                source,
                            });
                        }
                    }
                }
            }
            if self.children.iter().all(ChildStage::ready) {
                self.check(stages, stages.len() - 1)?;
                self.armed = false;
                return Ok(self
                    .children
                    .drain(..)
                    .map(|child| FinishedStage {
                        status: child.status.expect("child has been reaped"),
                        stdout: child.stdout.capture,
                        stderr: child.stderr.capture,
                    })
                    .collect());
            }
            let delay = self.config.get_timeout().map_or(interval, |duration| {
                interval.min(duration.saturating_sub(self.started.elapsed()))
            });
            thread::sleep(delay);
            interval = RESOLUTION.min(interval * 2);
        }
    }

    pub(crate) fn stop(&mut self) -> bool {
        self.armed = false;
        let started = Instant::now();
        // Attempt termination of every stage before joining readers or starting the reap loop.
        // Cancel readers to close their pipe ends, then poll for pending signals and exits.
        for child in &mut self.children {
            child.signal();
        }
        self.cancelled.store(true, Ordering::Release);
        loop {
            let mut finished = true;
            for child in &mut self.children {
                child.signal();
                if child.status.is_none() {
                    child.status = child.process.child().try_wait().ok().flatten();
                }
                finished &= child.signalled;
                finished &= child.status.is_some();
                finished &= child.stdout.stop_if_finished();
                finished &= child.stderr.stop_if_finished();
            }
            if finished {
                return !self.children.iter().any(|child| child.signal_failed);
            }
            let remaining = CLEANUP_GRACE.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                // Do not block the caller on an unresponsive OS process. Retry reap off the
                // caller's thread.
                let children = std::mem::take(&mut self.children);
                let _ = thread::Builder::new().spawn(move || {
                    for mut child in children {
                        if child.status.is_none() {
                            while child
                                .process
                                .child()
                                .wait()
                                .is_err_and(|error| error.kind() == io::ErrorKind::Interrupted)
                            {
                            }
                        }
                    }
                });
                return false;
            }
            thread::sleep(RESOLUTION.min(remaining));
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        if self.armed {
            self.stop();
        }
    }
}

#[derive(Clone, Copy)]
struct ReadConfig {
    limit: Option<usize>,
    policy: OutputLimitPolicy,
    discard: bool,
}

#[cfg(unix)]
trait PipeRead: Read + Send + std::os::fd::AsFd + 'static {}
#[cfg(unix)]
impl<T: Read + Send + std::os::fd::AsFd + 'static> PipeRead for T {}
#[cfg(windows)]
trait PipeRead: Read + Send + std::os::windows::io::AsHandle + 'static {}
#[cfg(windows)]
impl<T: Read + Send + std::os::windows::io::AsHandle + 'static> PipeRead for T {}
#[cfg(not(any(unix, windows)))]
trait PipeRead: Read + Send + 'static {}
#[cfg(not(any(unix, windows)))]
impl<T: Read + Send + 'static> PipeRead for T {}

fn spawn_reader(
    reader: impl PipeRead,
    config: ReadConfig,
    cancelled: &Arc<AtomicBool>,
) -> io::Result<Worker> {
    let cancelled = Arc::clone(cancelled);
    thread::Builder::new().spawn(move || read_pipe(reader, config, &cancelled))
}

fn read_pipe(
    mut reader: impl PipeRead,
    config: ReadConfig,
    cancelled: &AtomicBool,
) -> Result<Capture, ReaderError> {
    #[cfg(unix)]
    {
        use nix::fcntl::{FcntlArg, OFlag, fcntl};
        while !cancelled.load(Ordering::Acquire) {
            let result = (|| {
                let flags = OFlag::from_bits_retain(fcntl(&reader, FcntlArg::F_GETFL)?);
                fcntl(&reader, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))
            })();
            match result {
                Ok(_) => break,
                Err(nix::errno::Errno::EINTR) => (),
                Err(error) => return Err(ReaderError::Io(error.into())),
            }
        }
    }
    let mut output = Capture::default();
    let mut chunk = [0; 8192];
    while !cancelled.load(Ordering::Acquire) {
        let bytes = match read_chunk(&mut reader, &mut chunk) {
            Ok(0) => break,
            Ok(count) => &chunk[..count],
            #[cfg(unix)]
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                use nix::poll::{PollFd, PollFlags, poll};
                let mut fds = [PollFd::new(reader.as_fd(), PollFlags::POLLIN)];
                match poll(&mut fds, 20_u16) {
                    Ok(_) | Err(nix::errno::Errno::EINTR) => continue,
                    Err(error) => return Err(ReaderError::Io(error.into())),
                }
            }
            #[cfg(windows)]
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(RESOLUTION);
                continue;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(ReaderError::Io(error)),
        };
        if config.discard {
            continue;
        }
        if let Some(limit) = config.limit {
            let keep = bytes.len().min(limit - output.bytes.len());
            if bytes.len() != keep {
                if config.policy == OutputLimitPolicy::Abort {
                    return Err(ReaderError::Overflow(limit));
                }
                output.truncated = true;
            }
            let len = output.bytes.len();
            let capacity = output.bytes.capacity();
            if len + keep > capacity {
                let target = capacity.saturating_mul(2).max(len + keep).min(limit);
                output.bytes.reserve_exact(target - len);
            }
            output.bytes.extend_from_slice(&bytes[..keep]);
        } else {
            output.bytes.extend_from_slice(bytes);
        }
    }
    Ok(output)
}

#[cfg(not(windows))]
fn read_chunk(reader: &mut impl PipeRead, chunk: &mut [u8]) -> io::Result<usize> {
    reader.read(chunk)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use nix::errno::Errno;
    use std::os::fd::{AsFd, BorrowedFd};
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn signal_errors_are_distinct_from_interruption() {
        let (mut signalled, mut failed) = (false, false);
        record_signal(
            Err(io::ErrorKind::Interrupted.into()),
            &mut signalled,
            &mut failed,
        );
        assert!(!signalled && !failed);
        record_signal(
            Err(io::ErrorKind::PermissionDenied.into()),
            &mut signalled,
            &mut failed,
        );
        assert!(signalled && failed);
    }

    #[derive(Debug)]
    enum GroupAction {
        Signal(Result<(), Errno>),
        Reap(Option<ExitStatus>),
        #[cfg(target_vendor = "apple")]
        DenySignals,
    }

    // Inject killpg/wait results to cover cleanup decisions without a kernel race or setuid child.
    #[derive(Debug)]
    struct ScriptedGroup(std::vec::IntoIter<GroupAction>);

    impl ChildWrapper for ScriptedGroup {
        fn inner(&self) -> &dyn ChildWrapper {
            self
        }

        fn inner_mut(&mut self) -> &mut dyn ChildWrapper {
            self
        }

        fn into_inner(self: Box<Self>) -> Box<dyn ChildWrapper> {
            self
        }

        fn start_kill(&mut self) -> io::Result<()> {
            #[cfg(target_vendor = "apple")]
            if matches!(self.0.as_slice().first(), Some(GroupAction::DenySignals)) {
                return Err(Errno::EPERM.into());
            }
            let Some(GroupAction::Signal(result)) = self.0.next() else {
                panic!("unexpected group signal");
            };
            result.map_err(Into::into)
        }

        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            let Some(GroupAction::Reap(status)) = self.0.next() else {
                panic!("unexpected reap");
            };
            Ok(status)
        }
    }

    fn scripted_group(
        status: Option<ExitStatus>,
        actions: impl Into<Vec<GroupAction>>,
    ) -> ChildStage {
        ChildStage {
            process: ChildProcess::Wrapped(Box::new(ScriptedGroup(actions.into().into_iter()))),
            status,
            stdout: Reader::default(),
            stderr: Reader::default(),
            signalled: false,
            signal_failed: false,
        }
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn apple_group_signal_retries_eperm_immediately_after_reaping() {
        use GroupAction::{Reap, Signal};

        let exited = Some(ExitStatus::from_raw(0));
        for retry in [Ok(()), Err(Errno::ESRCH)] {
            let mut child = scripted_group(
                None,
                [Signal(Err(Errno::EPERM)), Reap(exited), Signal(retry)],
            );
            child.signal();
            assert!(child.signalled && !child.signal_failed, "{retry:?}");
            assert_eq!(child.status, exited);
        }
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn apple_group_signal_keeps_transient_eperm_pending_for_the_next_poll() {
        use GroupAction::{Reap, Signal};

        let exited = Some(ExitStatus::from_raw(0));
        let denied = || Signal(Err(Errno::EPERM));
        for (name, mut actions, status, expected_status) in [
            (
                "leader still exiting",
                vec![denied(), Reap(None)],
                None,
                None,
            ),
            (
                "denial after immediate retry",
                vec![denied(), Reap(exited), denied()],
                None,
                exited,
            ),
            ("already reaped", vec![denied()], exited, exited),
        ] {
            actions.push(Signal(Ok(())));
            let mut child = scripted_group(status, actions);
            child.signal();
            assert!(
                !child.signalled && !child.signal_failed,
                "{name}: signal not pending"
            );
            assert_eq!(child.status, expected_status, "{name}: leader status");
            child.signal();
            assert!(
                child.signalled && !child.signal_failed,
                "{name}: retry did not succeed"
            );
        }
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn apple_group_signal_retries_during_cleanup_after_the_leader_was_reaped() {
        use GroupAction::Signal;

        let mut supervisor = Supervisor::new(1, CommandDefaults::new(), Instant::now(), false);
        let denied = || Signal(Err(Errno::EPERM));
        let exited = Some(ExitStatus::from_raw(0));
        // Force stop to try again after its initial attempt and first cleanup poll.
        supervisor
            .children
            .push(scripted_group(exited, [denied(), denied(), Signal(Ok(()))]));

        assert!(supervisor.stop());
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn apple_group_signal_times_out_on_persistent_eperm() {
        let mut supervisor = Supervisor::new(1, CommandDefaults::new(), Instant::now(), false);
        let exited = Some(ExitStatus::from_raw(0));
        supervisor
            .children
            .push(scripted_group(exited, [GroupAction::DenySignals]));

        let started = Instant::now();
        assert!(!supervisor.stop());
        assert!(started.elapsed() >= CLEANUP_GRACE);
    }

    #[cfg(not(target_vendor = "apple"))]
    #[test]
    fn non_apple_group_signal_treats_eperm_as_final() {
        use GroupAction::{Reap, Signal};

        let exited = Some(ExitStatus::from_raw(0));
        let mut child = scripted_group(None, [Signal(Err(Errno::EPERM)), Reap(exited)]);
        child.signal();
        assert!(child.signalled && child.signal_failed);
        assert!(child.status.is_none());

        let mut supervisor = Supervisor::new(1, CommandDefaults::new(), Instant::now(), false);
        supervisor.children.push(child);
        assert!(!supervisor.stop());
        assert_eq!(supervisor.children[0].status, exited);
    }

    // Drive the private reap-before-collect ordering without relying on thread scheduling.
    #[test]
    fn overflow_survives_reaping_the_process_group() {
        use std::process::Stdio;

        let stages = [Command::new("/bin/sh")];
        let config = CommandDefaults::new()
            .max_output_bytes(2)
            .fail_on_output_limit(true)
            .timeout(Duration::from_secs(2));
        let mut supervisor = Supervisor::new(stages.len(), config, Instant::now(), false);
        let mut command = ProcessCommand::new(stages[0].get_program());
        command.args(["-c", "printf abc"]).stdout(Stdio::piped());
        let capture = CaptureConfig {
            limit: config.get_max_output_bytes(),
            policy: config.get_output_limit_policy(),
        };
        supervisor
            .spawn(command, &stages[0], true, false, [capture; 2])
            .unwrap();

        let child = &mut supervisor.children[0];
        child.status = Some(child.process.child().wait().unwrap());
        let Err(cause) = supervisor.wait(&stages) else {
            panic!("expected the reaped child's pipe to report overflow");
        };
        assert!(matches!(
            cause,
            Error::OutputTooLarge {
                stream: OutputStream::Stdout,
                limit: 2,
                ..
            }
        ));
        assert!(supervisor.stop(), "cleanup must preserve {cause:?}");
    }

    // The public process API does not expose a way to inject a pipe syscall failure.
    struct FailingPipe {
        pipe: io::PipeReader,
        reads: usize,
        panics: bool,
    }

    impl AsFd for FailingPipe {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.pipe.as_fd()
        }
    }

    impl Read for FailingPipe {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            self.reads += 1;
            if self.reads == 1 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            assert!(!self.panics, "reader test panic");
            Err(io::ErrorKind::PermissionDenied.into())
        }
    }

    #[test]
    fn reader_retries_interruption_and_reports_errors_or_panics() {
        for panics in [false, true] {
            let (pipe, _writer) = io::pipe().unwrap();
            let fixture = FailingPipe {
                pipe,
                reads: 0,
                panics,
            };
            let config = ReadConfig {
                limit: None,
                policy: OutputLimitPolicy::Truncate,
                discard: false,
            };
            let mut reader = Reader {
                worker: Some(
                    spawn_reader(fixture, config, &Arc::new(AtomicBool::new(false))).unwrap(),
                ),
                capture: Capture::default(),
            };
            let started = Instant::now();
            while !reader.worker.as_ref().unwrap().is_finished() {
                assert!(started.elapsed() < Duration::from_secs(2));
                thread::sleep(RESOLUTION);
            }
            let error = reader
                .collect(&Command::new("fixture"), OutputStream::Stderr)
                .unwrap_err();
            let Error::Capture { stream, source, .. } = error else {
                panic!("expected capture failure")
            };
            assert_eq!(stream, OutputStream::Stderr);
            assert_eq!(
                source.kind(),
                if panics {
                    io::ErrorKind::Other
                } else {
                    io::ErrorKind::PermissionDenied
                },
            );
        }
    }
}

#[cfg(windows)]
fn read_chunk(reader: &mut impl PipeRead, chunk: &mut [u8]) -> io::Result<usize> {
    // Rust supplies an overlapped read handle for piped child stdout/stderr. With no competing
    // reader, reading only the bytes that are already available cannot wait for an outside writer.
    match win_pipes_sys::peek_named_pipe(reader, None) {
        Ok(ready) if ready.total_bytes_available == 0 => Err(io::ErrorKind::WouldBlock.into()),
        Ok(ready) => {
            let len = chunk.len().min(ready.total_bytes_available as usize);
            reader.read(&mut chunk[..len])
        }
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(0),
        Err(error) => Err(error),
    }
}
