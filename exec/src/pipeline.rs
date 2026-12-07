//! Pipelines: several processes with each stage's stdout wired to the next stage's stdin.

use std::ffi::OsStr;
use std::io::{self, Read};
use std::process::{Child, ChildStderr, ChildStdout, Command as ProcessCommand, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

#[cfg(windows)]
use process_wrap::std::JobObject;
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
use process_wrap::std::{ChildWrapper, CommandWrap};

use crate::command::Command;
use crate::defaults::{CommandDefaults, OutputLimitPolicy, Override};
use crate::error::{Error, OutputStream};
use crate::output::{Output, Stage};

const POLL_INTERVAL: Duration = Duration::from_millis(5);

pub(crate) enum ManagedChild {
    Plain(Child),
    Wrapped(Box<dyn ChildWrapper>),
}

impl ManagedChild {
    pub(crate) fn spawn(mut command: ProcessCommand, isolate: bool) -> io::Result<Self> {
        if isolate {
            let mut wrapped = CommandWrap::from(command);
            #[cfg(unix)]
            wrapped.wrap(ProcessGroup::leader());
            #[cfg(windows)]
            wrapped.wrap(JobObject);
            Ok(Self::Wrapped(wrapped.spawn()?))
        } else {
            Ok(Self::Plain(command.spawn()?))
        }
    }

    fn stdout_take(&mut self) -> Option<ChildStdout> {
        match self {
            Self::Plain(child) => child.stdout.take(),
            Self::Wrapped(child) => child.stdout().take(),
        }
    }

    fn stderr_take(&mut self) -> Option<ChildStderr> {
        match self {
            Self::Plain(child) => child.stderr.take(),
            Self::Wrapped(child) => child.stderr().take(),
        }
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self {
            Self::Plain(child) => child.try_wait(),
            Self::Wrapped(child) => child.try_wait(),
        }
    }

    pub(crate) fn wait(&mut self) -> io::Result<ExitStatus> {
        match self {
            Self::Plain(child) => child.wait(),
            Self::Wrapped(child) => child.wait(),
        }
    }

    pub(crate) fn kill(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(child) => child.kill(),
            Self::Wrapped(child) => child.kill(),
        }
    }
}

pub(crate) fn wait_single_with_timeout(
    child: &mut ManagedChild,
    program: &OsStr,
    timeout: Option<Duration>,
) -> Result<ExitStatus, Error> {
    let Some(duration) = timeout else {
        return child.wait().map_err(|source| Error::Wait {
            program: program.to_os_string(),
            source,
        });
    };

    let deadline = Instant::now() + duration;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Error::TimedOut {
                        program: program.to_os_string(),
                        duration,
                    });
                }
                thread::sleep(POLL_INTERVAL);
            }
            Err(source) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Wait {
                    program: program.to_os_string(),
                    source,
                });
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct ExecutionConfig {
    max_output_bytes: Override<usize>,
    output_limit_policy: Option<OutputLimitPolicy>,
    isolate_process_tree: Option<bool>,
    timeout: Override<Duration>,
    ignore_defaults: bool,
}

#[derive(Clone, Copy, Debug)]
struct EffectiveConfig {
    max_output_bytes: Option<usize>,
    output_limit_policy: OutputLimitPolicy,
    isolate_process_tree: bool,
    timeout: Option<Duration>,
}

impl ExecutionConfig {
    fn resolve(self) -> EffectiveConfig {
        let base = if self.ignore_defaults {
            CommandDefaults::default()
        } else {
            crate::defaults()
        };
        EffectiveConfig {
            max_output_bytes: self.max_output_bytes.resolve(base.get_max_output_bytes()),
            output_limit_policy: self
                .output_limit_policy
                .unwrap_or_else(|| base.get_output_limit_policy()),
            isolate_process_tree: self
                .isolate_process_tree
                .unwrap_or_else(|| base.get_isolate_process_tree()),
            timeout: self.timeout.resolve(base.get_timeout()),
        }
    }
}

/// Several commands run at once, each stage's stdout handed to the next stage's stdin.
///
/// Every stage is started before the first one is waited for, so a full pipe buffer cannot
/// deadlock the chain. A three-stage pipeline is the same shape as a two-stage one; nothing
/// special-cases the first and last stage beyond where stdin and stdout go.
#[derive(Debug)]
pub struct Pipeline {
    stages: Vec<Command>,
    config: ExecutionConfig,
}

impl Pipeline {
    pub(crate) fn new(stages: Vec<Command>) -> Self {
        let mut max_output_bytes = Override::Inherit;
        let mut output_limit_policy = None;
        let mut isolate_process_tree = None;
        let mut timeout = Override::Inherit;

        for stage in &stages {
            max_output_bytes = merge_opt_limit(max_output_bytes, stage.output_limit_override());
            output_limit_policy =
                merge_policy(output_limit_policy, stage.output_limit_policy_override());
            isolate_process_tree =
                merge_isolate(isolate_process_tree, stage.isolate_process_tree_override());
            timeout = merge_opt_timeout(timeout, stage.timeout_override());
        }

        let ignore_defaults = !stages.is_empty() && stages.iter().all(Command::ignores_defaults);

        Self {
            stages,
            config: ExecutionConfig {
                max_output_bytes,
                output_limit_policy,
                isolate_process_tree,
                timeout,
                ignore_defaults,
            },
        }
    }

    /// Appends a stage whose stdin is the previous stage's stdout.
    #[must_use]
    pub fn pipe(mut self, next: Command) -> Self {
        self.config.max_output_bytes =
            merge_opt_limit(self.config.max_output_bytes, next.output_limit_override());
        self.config.output_limit_policy = merge_policy(
            self.config.output_limit_policy,
            next.output_limit_policy_override(),
        );
        self.config.isolate_process_tree = merge_isolate(
            self.config.isolate_process_tree,
            next.isolate_process_tree_override(),
        );
        self.config.timeout = merge_opt_timeout(self.config.timeout, next.timeout_override());
        self.config.ignore_defaults = self.config.ignore_defaults && next.ignores_defaults();
        self.stages.push(next);
        self
    }

    /// Parses `command` and appends it as the last stage.
    ///
    /// # Errors
    ///
    /// Returns [`Error::EmptyCommand`] when `command` contains no program name.
    pub fn pipe_parse(mut self, command: &str) -> Result<Self, Error> {
        self.stages.push(Command::parse(command)?);
        Ok(self)
    }

    /// Limits the number of captured bytes retained per stream (`stdout` or `stderr`).
    ///
    /// Excess bytes continue to be drained and discarded unless
    /// [`Pipeline::output_limit_policy`] or [`Pipeline::fail_on_output_limit`] enables
    /// [`OutputLimitPolicy::Abort`].
    #[must_use]
    pub const fn max_output_bytes(mut self, limit: usize) -> Self {
        self.config.max_output_bytes = Override::Set(limit);
        self
    }

    /// Removes any captured-byte limit for this pipeline, overriding any global default from
    /// [`crate::set_defaults`].
    #[must_use]
    pub const fn no_output_limit(mut self) -> Self {
        self.config.max_output_bytes = Override::Clear;
        self
    }

    /// Controls whether exceeding `max_output_bytes` truncates output or aborts the pipeline.
    #[must_use]
    pub const fn output_limit_policy(mut self, policy: OutputLimitPolicy) -> Self {
        self.config.output_limit_policy = Some(policy);
        self
    }

    /// Convenience helper setting [`OutputLimitPolicy::Abort`] when `fail` is `true` and
    /// [`OutputLimitPolicy::Truncate`] when `fail` is `false`.
    #[must_use]
    pub const fn fail_on_output_limit(mut self, fail: bool) -> Self {
        self.config.output_limit_policy = Some(if fail {
            OutputLimitPolicy::Abort
        } else {
            OutputLimitPolicy::Truncate
        });
        self
    }

    /// Configures whether stages run inside isolated process groups (Unix) or job objects
    /// (Windows) so cleanup kills the entire descendant tree.
    #[must_use]
    pub const fn isolate_process_tree(mut self, isolate: bool) -> Self {
        self.config.isolate_process_tree = Some(isolate);
        self
    }

    /// Limits total execution time for this pipeline, killing every stage's process tree and
    /// returning [`Error::TimedOut`] if exceeded.
    #[must_use]
    pub const fn timeout(mut self, duration: Duration) -> Self {
        self.config.timeout = Override::Set(duration);
        self
    }

    /// Clears any execution timeout for this pipeline, overriding any global default from
    /// [`crate::set_defaults`].
    #[must_use]
    pub const fn no_timeout(mut self) -> Self {
        self.config.timeout = Override::Clear;
        self
    }

    /// Ignores application-wide defaults configured via [`crate::set_defaults`] for this pipeline.
    #[must_use]
    pub const fn ignore_defaults(mut self) -> Self {
        self.config.ignore_defaults = true;
        self
    }

    /// Runs every stage, capturing each stage's stderr and the last stage's stdout.
    ///
    /// The returned [`Output`] describes the last stage. Earlier stages are in
    /// [`Output::stages`], with their captured stderr and the exit code of each. A non-zero exit is
    /// not an error until the caller asks for one with [`Output::to_error`].
    ///
    /// An earlier stage that ends on a signal is recorded on that stage, as `128` plus the signal
    /// number. Only the last stage decides whether the pipeline failed, so `yes | head -n 1`
    /// returns the reader's result even though the writer was killed by `SIGPIPE`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Spawn`] when a stage cannot start; stages already started are killed and
    /// waited for first. Returns [`Error::Wait`] when a status cannot be collected,
    /// [`Error::OutputTooLarge`] when [`OutputLimitPolicy::Abort`] triggers, [`Error::TimedOut`]
    /// when a timeout expires, and [`Error::Terminated`] only when the last stage was killed by a
    /// signal.
    pub fn output(self) -> Result<Output, Error> {
        execute(self.stages, Mode::Capture, self.config)
    }

    /// Runs every stage without overriding the first stage's stdin, the last stage's stdout, or any
    /// stage's stderr.
    ///
    /// Unconfigured streams use [`std::process::Command`] defaults (inherited), while explicit
    /// settings from [`Command::stdin`], [`Command::stdout`], and [`Command::stderr`] are honoured.
    /// Any stream configured as [`Stdio::piped()`] is drained and returned in [`Output`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Spawn`] when a stage cannot start; stages already started are killed and
    /// waited for first. Returns [`Error::Wait`] when a status cannot be collected,
    /// [`Error::OutputTooLarge`] when [`OutputLimitPolicy::Abort`] triggers, [`Error::TimedOut`]
    /// when a timeout expires, and [`Error::Terminated`] only when the last stage was killed by a
    /// signal.
    pub fn exec(self) -> Result<Output, Error> {
        execute(self.stages, Mode::Exec, self.config)
    }

    /// Enforces inherited stdout and stderr on the last stage, and defaults the first stage's
    /// stdin to inherited unless configured with [`Command::stdin`].
    ///
    /// Any prior [`Command::stdout`] or [`Command::stderr`] configuration on the last stage is
    /// overridden. Earlier stages' stderr is still captured. The returned [`Output`] carries the
    /// exit code and the per-stage records, and empty captured buffers for the last stage.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Spawn`] when a stage cannot start; stages already started are killed and
    /// waited for first. Returns [`Error::Wait`] when a status cannot be collected,
    /// [`Error::OutputTooLarge`] when [`OutputLimitPolicy::Abort`] triggers, [`Error::TimedOut`]
    /// when a timeout expires, and [`Error::Terminated`] only when the last stage was killed by a
    /// signal.
    pub fn run(self) -> Result<Output, Error> {
        execute(self.stages, Mode::Inherit, self.config)
    }
}

const fn merge_opt_limit(left: Override<usize>, right: Override<usize>) -> Override<usize> {
    match (left, right) {
        (Override::Set(a), Override::Set(b)) => Override::Set(if a < b { a } else { b }),
        (Override::Set(limit), _) | (_, Override::Set(limit)) => Override::Set(limit),
        (Override::Clear, _) | (_, Override::Clear) => Override::Clear,
        (Override::Inherit, Override::Inherit) => Override::Inherit,
    }
}

const fn merge_opt_timeout(
    left: Override<Duration>,
    right: Override<Duration>,
) -> Override<Duration> {
    match (left, right) {
        (Override::Set(a), Override::Set(b)) => {
            Override::Set(if a.as_nanos() < b.as_nanos() { a } else { b })
        }
        (Override::Set(limit), _) | (_, Override::Set(limit)) => Override::Set(limit),
        (Override::Clear, _) | (_, Override::Clear) => Override::Clear,
        (Override::Inherit, Override::Inherit) => Override::Inherit,
    }
}

const fn merge_policy(
    left: Option<OutputLimitPolicy>,
    right: Option<OutputLimitPolicy>,
) -> Option<OutputLimitPolicy> {
    match (left, right) {
        (Some(OutputLimitPolicy::Abort), _) | (_, Some(OutputLimitPolicy::Abort)) => {
            Some(OutputLimitPolicy::Abort)
        }
        (Some(OutputLimitPolicy::Truncate), _) | (_, Some(OutputLimitPolicy::Truncate)) => {
            Some(OutputLimitPolicy::Truncate)
        }
        (None, None) => None,
    }
}

const fn merge_isolate(left: Option<bool>, right: Option<bool>) -> Option<bool> {
    match (left, right) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), _) | (_, Some(false)) => Some(false),
        (None, None) => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Capture,
    Inherit,
    Exec,
}

#[derive(Default)]
struct CapturedStream {
    bytes: Vec<u8>,
    truncated: bool,
    overflowed: bool,
}

struct ReaderCountGuard(Arc<AtomicUsize>);

impl Drop for ReaderCountGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

struct SpawnedPipeline {
    children: Vec<ManagedChild>,
    stderr_readers: Vec<Option<JoinHandle<CapturedStream>>>,
    stdout_reader: Option<JoinHandle<CapturedStream>>,
    active_readers: Arc<AtomicUsize>,
}

fn spawn_stages(
    stages: &mut [Command],
    mode: Mode,
    config: EffectiveConfig,
    isolate: bool,
    abort: Option<&Arc<AtomicBool>>,
) -> Result<SpawnedPipeline, Error> {
    let last_index = stages.len().saturating_sub(1);
    let active_readers = Arc::new(AtomicUsize::new(0));
    let mut children: Vec<ManagedChild> = Vec::with_capacity(stages.len());
    let mut stderr_readers: Vec<Option<JoinHandle<CapturedStream>>> =
        Vec::with_capacity(stages.len());
    let mut stdout_reader: Option<JoinHandle<CapturedStream>> = None;
    let mut stdin_of_next: Option<ChildStdout> = None;

    for (index, stage) in stages.iter_mut().enumerate() {
        stage.fire_hooks();
        let is_first = index == 0;
        let is_last = index == last_index;
        let command = configure_stage_command(stage, stdin_of_next.take(), is_first, is_last, mode);

        let mut child = match ManagedChild::spawn(command, isolate) {
            Ok(child) => child,
            Err(source) => {
                stop(&mut children, &mut stderr_readers, &mut stdout_reader);
                return Err(Error::Spawn {
                    program: stage.get_program().to_os_string(),
                    source,
                });
            }
        };

        let child_stderr = child.stderr_take();
        let child_stdout = child.stdout_take();
        children.push(child);

        let stderr_handle = match child_stderr {
            Some(stderr) => match spawn_reader(
                stderr,
                config.max_output_bytes,
                config.output_limit_policy,
                abort.cloned(),
                &active_readers,
            ) {
                Ok(handle) => Some(handle),
                Err(source) => {
                    stop(&mut children, &mut stderr_readers, &mut stdout_reader);
                    return Err(Error::Spawn {
                        program: stage.get_program().to_os_string(),
                        source,
                    });
                }
            },
            None => None,
        };
        stderr_readers.push(stderr_handle);

        if is_last {
            if let Some(stdout) = child_stdout {
                match spawn_reader(
                    stdout,
                    config.max_output_bytes,
                    config.output_limit_policy,
                    abort.cloned(),
                    &active_readers,
                ) {
                    Ok(handle) => stdout_reader = Some(handle),
                    Err(source) => {
                        stop(&mut children, &mut stderr_readers, &mut stdout_reader);
                        return Err(Error::Spawn {
                            program: stage.get_program().to_os_string(),
                            source,
                        });
                    }
                }
            }
        } else {
            stdin_of_next = child_stdout;
        }
    }

    Ok(SpawnedPipeline {
        children,
        stderr_readers,
        stdout_reader,
        active_readers,
    })
}

fn execute(
    mut stages: Vec<Command>,
    mode: Mode,
    raw_config: ExecutionConfig,
) -> Result<Output, Error> {
    let config = raw_config.resolve();
    let started_at = SystemTime::now();
    let last_index = stages.len().saturating_sub(1);
    let abort_on_limit =
        config.max_output_bytes.is_some() && config.output_limit_policy == OutputLimitPolicy::Abort;
    let isolate = config.isolate_process_tree || config.timeout.is_some() || abort_on_limit;
    let abort = abort_on_limit.then(|| Arc::new(AtomicBool::new(false)));

    let mut spawned = spawn_stages(&mut stages, mode, config, isolate, abort.as_ref())?;

    let wait_outcome = wait_all(
        &mut spawned.children,
        &stages,
        abort.as_deref(),
        config.timeout,
        &spawned.active_readers,
    );
    let mut stage_stderr: Vec<CapturedStream> = spawned
        .stderr_readers
        .into_iter()
        .map(|reader| reader.map_or_default(finish))
        .collect();
    let mut last_stdout = spawned.stdout_reader.map_or_default(finish);

    let statuses = match wait_outcome {
        WaitOutcome::Finished(statuses) => statuses,
        WaitOutcome::Aborted => {
            return Err(output_too_large_error(
                &stages,
                &stage_stderr,
                &last_stdout,
                config.max_output_bytes.unwrap_or(0),
            ));
        }
        WaitOutcome::TimedOut {
            stage_index,
            duration,
        } => {
            return Err(Error::TimedOut {
                program: stages[stage_index].get_program().to_os_string(),
                duration,
            });
        }
        WaitOutcome::Failed(error) => return Err(error),
    };

    if abort_on_limit
        && (last_stdout.overflowed || stage_stderr.iter().any(|stream| stream.overflowed))
    {
        return Err(output_too_large_error(
            &stages,
            &stage_stderr,
            &last_stdout,
            config.max_output_bytes.unwrap_or(0),
        ));
    }

    if let Some(last_status) = statuses.get(last_index)
        && last_status.code().is_none()
    {
        return Err(Error::Terminated {
            program: stages[last_index].get_program().to_os_string(),
        });
    }

    let stage_outputs =
        build_stage_outputs(&stages, &statuses, &mut stage_stderr, &mut last_stdout);
    let last = &stage_outputs[last_index];

    Ok(Output {
        stdout: last.stdout.clone(),
        stderr: last.stderr.clone(),
        stdout_truncated: last.stdout_truncated,
        stderr_truncated: last.stderr_truncated,
        status: last.status,
        code: last.code,
        program: last.program.clone(),
        args: last.args.clone(),
        started_at,
        ended_at: SystemTime::now(),
        stages: stage_outputs,
    })
}

fn output_too_large_error(
    stages: &[Command],
    stage_stderr: &[CapturedStream],
    last_stdout: &CapturedStream,
    limit: usize,
) -> Error {
    let last_index = stages.len().saturating_sub(1);
    if last_stdout.overflowed {
        return Error::OutputTooLarge {
            program: stages[last_index].get_program().to_os_string(),
            stream: OutputStream::Stdout,
            limit,
        };
    }
    if let Some((index, _)) = stage_stderr
        .iter()
        .enumerate()
        .find(|(_, stream)| stream.overflowed)
    {
        return Error::OutputTooLarge {
            program: stages[index].get_program().to_os_string(),
            stream: OutputStream::Stderr,
            limit,
        };
    }
    Error::OutputTooLarge {
        program: stages[last_index].get_program().to_os_string(),
        stream: OutputStream::Stdout,
        limit,
    }
}

fn build_stage_outputs(
    stages: &[Command],
    statuses: &[ExitStatus],
    stage_stderr: &mut [CapturedStream],
    last_stdout: &mut CapturedStream,
) -> Vec<Stage> {
    let last_index = stages.len().saturating_sub(1);
    let mut stage_outputs = Vec::with_capacity(stages.len());
    for (index, (stage, &status)) in stages.iter().zip(statuses).enumerate() {
        let (stdout, stdout_truncated) = if index == last_index {
            (
                std::mem::take(&mut last_stdout.bytes),
                last_stdout.truncated,
            )
        } else {
            (Vec::new(), false)
        };
        let (stderr, stderr_truncated) = stage_stderr.get_mut(index).map_or_else(
            || (Vec::new(), false),
            |stream| (std::mem::take(&mut stream.bytes), stream.truncated),
        );
        stage_outputs.push(Stage {
            program: stage.get_program().to_os_string(),
            args: stage.arguments_slice().to_vec(),
            status,
            code: exit_code(status),
            stdout,
            stderr,
            stdout_truncated,
            stderr_truncated,
        });
    }
    stage_outputs
}

fn configure_stage_command(
    stage: &mut Command,
    stdin_of_next: Option<ChildStdout>,
    is_first: bool,
    is_last: bool,
    mode: Mode,
) -> ProcessCommand {
    let mut command = stage.process_command();
    match mode {
        Mode::Exec => {
            if let Some(cfg) = stage.take_stdin() {
                drop(stdin_of_next);
                command.stdin(cfg);
            } else if let Some(stdout) = stdin_of_next {
                command.stdin(Stdio::from(stdout));
            } else if !is_first {
                command.stdin(Stdio::null());
            }
        }
        Mode::Capture => {
            if let Some(stdout) = stdin_of_next {
                command.stdin(Stdio::from(stdout));
            } else {
                command.stdin(stage.take_stdin().unwrap_or_else(Stdio::null));
            }
        }
        Mode::Inherit => {
            if let Some(stdout) = stdin_of_next {
                command.stdin(Stdio::from(stdout));
            } else {
                command.stdin(stage.take_stdin().unwrap_or_else(Stdio::inherit));
            }
        }
    }

    match mode {
        Mode::Capture => {
            command.stdout(Stdio::piped());
        }
        Mode::Inherit => {
            if is_last {
                let _ = stage.take_stdout();
                command.stdout(Stdio::inherit());
            } else {
                command.stdout(Stdio::piped());
            }
        }
        Mode::Exec => {
            if let Some(cfg) = stage.take_stdout() {
                command.stdout(cfg);
            } else if !is_last {
                command.stdout(Stdio::piped());
            }
        }
    }

    match mode {
        Mode::Capture => {
            command.stderr(Stdio::piped());
        }
        Mode::Inherit => {
            if is_last {
                let _ = stage.take_stderr();
                command.stderr(Stdio::inherit());
            } else {
                command.stderr(Stdio::piped());
            }
        }
        Mode::Exec => {
            if let Some(cfg) = stage.take_stderr() {
                command.stderr(cfg);
            }
        }
    }

    command
}

enum WaitOutcome {
    Finished(Vec<ExitStatus>),
    Aborted,
    TimedOut {
        stage_index: usize,
        duration: Duration,
    },
    Failed(Error),
}

fn wait_all(
    children: &mut [ManagedChild],
    stages: &[Command],
    abort: Option<&AtomicBool>,
    timeout: Option<Duration>,
    active_readers: &AtomicUsize,
) -> WaitOutcome {
    if abort.is_none() && timeout.is_none() {
        return wait_plain(children, stages);
    }
    wait_monitored(children, stages, abort, timeout, active_readers)
}

fn wait_plain(children: &mut [ManagedChild], stages: &[Command]) -> WaitOutcome {
    let mut statuses = Vec::with_capacity(children.len());
    let mut first_error = None;

    for (child, stage) in children.iter_mut().zip(stages) {
        match child.wait() {
            Ok(status) => statuses.push(status),
            Err(source) if first_error.is_none() => {
                first_error = Some(Error::Wait {
                    program: stage.get_program().to_os_string(),
                    source,
                });
            }
            Err(_) => {}
        }
    }

    match first_error {
        Some(error) => WaitOutcome::Failed(error),
        None => WaitOutcome::Finished(statuses),
    }
}

fn wait_monitored(
    children: &mut [ManagedChild],
    stages: &[Command],
    abort: Option<&AtomicBool>,
    timeout: Option<Duration>,
    active_readers: &AtomicUsize,
) -> WaitOutcome {
    let deadline = timeout.map(|duration| Instant::now() + duration);
    let mut statuses: Vec<Option<ExitStatus>> = vec![None; children.len()];

    loop {
        if abort.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            kill_all_and_reap(children, &mut statuses);
            return WaitOutcome::Aborted;
        }

        if let Some((duration, limit_at)) = timeout.zip(deadline)
            && Instant::now() >= limit_at
        {
            let stage_index = statuses
                .iter()
                .position(Option::is_none)
                .unwrap_or_else(|| stages.len().saturating_sub(1));
            kill_all_and_reap(children, &mut statuses);
            return WaitOutcome::TimedOut {
                stage_index,
                duration,
            };
        }

        let mut any_running = false;
        for (index, (child, stage)) in children.iter_mut().zip(stages).enumerate() {
            if statuses[index].is_some() {
                continue;
            }
            match child.try_wait() {
                Ok(Some(status)) => statuses[index] = Some(status),
                Ok(None) => any_running = true,
                Err(source) => {
                    kill_all_and_reap(children, &mut statuses);
                    return WaitOutcome::Failed(Error::Wait {
                        program: stage.get_program().to_os_string(),
                        source,
                    });
                }
            }
        }

        let readers_finished = active_readers.load(Ordering::Acquire) == 0;
        if abort.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            kill_all_and_reap(children, &mut statuses);
            return WaitOutcome::Aborted;
        }

        if !any_running && readers_finished {
            return WaitOutcome::Finished(statuses.into_iter().flatten().collect());
        }

        thread::sleep(POLL_INTERVAL);
    }
}

fn kill_all_and_reap(children: &mut [ManagedChild], statuses: &mut [Option<ExitStatus>]) {
    for (child, status) in children.iter_mut().zip(statuses.iter()) {
        if matches!(child, ManagedChild::Wrapped(_)) || status.is_none() {
            let _ = child.kill();
        }
    }
    for (child, status) in children.iter_mut().zip(statuses.iter_mut()) {
        if status.is_none() {
            *status = child.wait().ok();
        }
    }
}

/// `128` plus the signal number for a signalled process, matching a shell.
fn exit_code(status: ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }

    0
}

fn stop(
    children: &mut [ManagedChild],
    stderr_readers: &mut Vec<Option<JoinHandle<CapturedStream>>>,
    stdout_reader: &mut Option<JoinHandle<CapturedStream>>,
) {
    for child in children.iter_mut() {
        let _ = child.kill();
    }
    for child in children.iter_mut() {
        let _ = child.wait();
    }
    for reader in stderr_readers.drain(..).flatten() {
        let _ = reader.join();
    }
    if let Some(reader) = stdout_reader.take() {
        let _ = reader.join();
    }
}

fn spawn_reader<R: Read + Send + 'static>(
    mut reader: R,
    limit: Option<usize>,
    policy: OutputLimitPolicy,
    abort: Option<Arc<AtomicBool>>,
    active_readers: &Arc<AtomicUsize>,
) -> io::Result<JoinHandle<CapturedStream>> {
    active_readers.fetch_add(1, Ordering::Relaxed);
    let guard_counter = Arc::clone(active_readers);
    match thread::Builder::new().spawn(move || {
        let _guard = ReaderCountGuard(guard_counter);
        let mut buffer = Vec::new();
        let mut truncated = false;
        let mut chunk = [0_u8; 8192];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(count) => match limit {
                    None => buffer.extend_from_slice(&chunk[..count]),
                    Some(max) => match policy {
                        OutputLimitPolicy::Truncate => {
                            if buffer.len() < max {
                                let keep = count.min(max - buffer.len());
                                buffer.extend_from_slice(&chunk[..keep]);
                                if count > keep {
                                    truncated = true;
                                }
                            } else {
                                truncated = true;
                            }
                        }
                        OutputLimitPolicy::Abort => {
                            if buffer.len().saturating_add(count) > max {
                                if let Some(flag) = &abort {
                                    flag.store(true, Ordering::Release);
                                }
                                return CapturedStream {
                                    bytes: buffer,
                                    truncated: true,
                                    overflowed: true,
                                };
                            }
                            buffer.extend_from_slice(&chunk[..count]);
                        }
                    },
                },
            }
        }
        CapturedStream {
            bytes: buffer,
            truncated,
            overflowed: false,
        }
    }) {
        Ok(handle) => Ok(handle),
        Err(error) => {
            active_readers.fetch_sub(1, Ordering::Release);
            Err(error)
        }
    }
}

fn finish(reader: JoinHandle<CapturedStream>) -> CapturedStream {
    reader.join().unwrap_or_default()
}
