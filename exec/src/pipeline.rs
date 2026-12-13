//! Pipelines: several processes with each stage's stdout wired to the next stage's stdin.

use std::process::{Command as ProcessCommand, ExitStatus, Stdio};
use std::time::{Duration, Instant, SystemTime};

use crate::command::Command;
use crate::defaults::{CaptureConfig, CommandDefaults, ExecutionOverrides, OutputLimitPolicy};
use crate::error::Error;
use crate::output::{EarlierStage, Output};
use crate::supervisor::{FinishedStage, Supervisor};

/// Several commands run concurrently, with a pipe between adjacent stages by default.
///
/// The supervisor snapshots the defaults before running any hook. Each stage applies its own
/// overrides to its base. The lowest finite timeout and fallback capture limit, Abort fallback
/// policy, and tree isolation win across stages. A stage's stream overrides apply only to that
/// stream and stage. Explicit pipeline options take precedence over all stage settings. A timeout
/// or an aborting limit on a potentially captured stream enables isolation for all stages.
#[derive(Debug)]
pub struct Pipeline {
    stages: Vec<Command>,
    overrides: ExecutionOverrides,
}

impl Pipeline {
    pub(crate) fn new(stages: Vec<Command>) -> Self {
        Self {
            stages,
            overrides: ExecutionOverrides::default(),
        }
    }

    /// Appends a stage whose stdin defaults to the previous stage's stdout.
    #[must_use]
    pub fn pipe(mut self, next: Command) -> Self {
        self.stages.push(next);
        self
    }

    /// Parses and appends a stage, using the same policy as [`Pipeline::pipe`].
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Command::parse`].
    pub fn pipe_parse(self, command: &str) -> Result<Self, Error> {
        Ok(self.pipe(Command::parse(command)?))
    }

    /// Limits the retained bytes per captured stream, overriding all stage limits.
    #[must_use]
    pub const fn max_output_bytes(mut self, limit: usize) -> Self {
        self.overrides.limit(Some(limit));
        self
    }

    /// Removes any capture limit for this pipeline, overriding all stage limits.
    #[must_use]
    pub const fn no_output_limit(mut self) -> Self {
        self.overrides.limit(None);
        self
    }

    /// Sets the policy for captured streams that exceed the pipeline's effective limit.
    #[must_use]
    pub const fn output_limit_policy(mut self, policy: OutputLimitPolicy) -> Self {
        self.overrides.policy(policy);
        self
    }

    /// Uses [`OutputLimitPolicy::Abort`] when `fail` is `true`, or
    /// [`OutputLimitPolicy::Truncate`] otherwise.
    #[must_use]
    pub const fn fail_on_output_limit(self, fail: bool) -> Self {
        self.output_limit_policy(OutputLimitPolicy::from_abort(fail))
    }

    /// Uses separate process groups (Unix) or job objects (Windows) for each stage.
    /// See [`Command::isolate_process_tree`] for platform limits.
    #[must_use]
    pub const fn isolate_process_tree(mut self, isolate: bool) -> Self {
        self.overrides.isolate(isolate);
        self
    }

    /// Sets one timeout for startup, wait, and output drain across all stages.
    ///
    /// A synchronous spawn or logging hook cannot be interrupted. Failure cleanup has a separate
    /// finite grace period.
    #[must_use]
    pub const fn timeout(mut self, duration: Duration) -> Self {
        self.overrides.timeout(Some(duration));
        self
    }

    /// Clears the execution timeout, overriding all stage timeouts.
    #[must_use]
    pub const fn no_timeout(mut self) -> Self {
        self.overrides.timeout(None);
        self
    }

    /// Supplies an empty baseline to stages that do not supply their own defaults.
    #[must_use]
    pub const fn ignore_defaults(mut self) -> Self {
        self.overrides.ignore_defaults();
        self
    }

    /// Supplies caller-owned defaults instead of the global snapshot.
    ///
    /// Stages with their own baseline keep it. [`Pipeline::ignore_defaults`] takes precedence
    /// over this baseline.
    #[must_use]
    pub const fn with_defaults(mut self, defaults: CommandDefaults) -> Self {
        self.overrides.with_defaults(defaults);
        self
    }

    /// Runs the pipeline, capturing each stage's stderr and the last stage's stdout by default.
    ///
    /// Explicit stdio settings take precedence unless merging with [`Command::merge_stderr`].
    /// Unconnected stdin defaults to EOF. Use
    /// [`Output::stages`] to inspect each stage. An earlier stage that ends on a Unix signal has
    /// code `128` plus the signal number. Only the final stage determines [`Output::is_ok`].
    ///
    /// # Errors
    ///
    /// Fails on invalid input, startup or wait errors, pipe reader failure, timeout, or an
    /// aborting capture limit. A signal on the final stage yields [`Error::Terminated`].
    pub fn output(self) -> Result<Output, Error> {
        self.execute(Mode::Capture)
    }

    /// Runs the pipeline with explicit stdio settings or inherited unconnected streams.
    ///
    /// A disconnected downstream stdin with no explicit setting receives EOF. Explicit piped
    /// stdout on intermediate stages is still transport to the next stage. Piped stderr and
    /// last-stage piped stdout are captured. Unowned piped stdin receives EOF.
    ///
    /// # Errors
    ///
    /// Returns the same execution errors as [`Pipeline::output`].
    pub fn exec(self) -> Result<Output, Error> {
        self.execute(Mode::Exec)
    }

    /// Runs the pipeline with inherited final stdout and stderr, overriding those two settings.
    ///
    /// Earlier stderr defaults to capture. Other explicit stdio settings still apply.
    ///
    /// # Errors
    ///
    /// Returns the same execution errors as [`Pipeline::output`].
    pub fn run(self) -> Result<Output, Error> {
        self.execute(Mode::Inherit)
    }

    pub(crate) fn execute(mut self, mode: Mode) -> Result<Output, Error> {
        let started = Instant::now();
        let started_at = SystemTime::now();
        let (config, captures) = self.execution_config(mode);
        for stage in &self.stages {
            stage.validate()?;
        }

        let mut supervisor =
            Supervisor::new(self.stages.len(), config, started, mode == Mode::Status);
        let result = self
            .spawn_stages(&mut supervisor, mode, captures)
            .and_then(|()| supervisor.wait(&self.stages));
        let finished = match result {
            Ok(finished) => finished,
            Err(cause) => {
                let complete = supervisor.stop();
                return Err(if complete {
                    cause
                } else {
                    Error::CleanupIncomplete {
                        cause: Box::new(cause),
                    }
                });
            }
        };
        let ended_at = SystemTime::now();

        let mut cleanup_error = None;
        for stage in &mut self.stages {
            if let Err(source) = stage.cleanup_temp() {
                cleanup_error.get_or_insert(Error::TempCleanup { source });
            }
        }
        if let Some(duration) = config.get_timeout()
            && started.elapsed() >= duration
        {
            let program = self
                .stages
                .last()
                .expect("pipeline always has a stage")
                .get_program();
            return Err(Error::TimedOut {
                program: program.to_os_string(),
                duration,
            });
        }

        let mut pairs = self.stages.into_iter().zip(finished);
        let (last, last_result) = pairs.next_back().expect("pipeline always has a stage");
        let FinishedStage {
            status,
            stdout,
            stderr,
        } = last_result;
        let (program, args) = last.into_invocation();
        if status.code().is_none() && mode != Mode::Status {
            return Err(Error::Terminated { program, status });
        }
        if let Some(error) = cleanup_error {
            return Err(error);
        }
        let earlier_stages = pairs
            .map(|(stage, result)| {
                let (program, args) = stage.into_invocation();
                EarlierStage {
                    program,
                    args,
                    status: result.status,
                    code: exit_code(result.status),
                    stderr: result.stderr.bytes,
                    stderr_truncated: result.stderr.truncated,
                }
            })
            .collect();
        Ok(Output {
            stdout: stdout.bytes,
            stderr: stderr.bytes,
            stdout_truncated: stdout.truncated,
            stderr_truncated: stderr.truncated,
            status,
            code: exit_code(status),
            program,
            args,
            started_at,
            ended_at,
            earlier_stages,
        })
    }

    fn execution_config(&self, mode: Mode) -> (CommandDefaults, Vec<[CaptureConfig; 2]>) {
        let base = self.overrides.base(crate::defaults());
        let reduced = self
            .stages
            .iter()
            .map(|stage| stage.resolve(base))
            .reduce(CommandDefaults::reduce)
            .expect("pipeline always has a stage");
        let mut config = self.overrides.apply(reduced);
        let captures: Vec<_> = self
            .stages
            .iter()
            .map(|stage| {
                [
                    self.overrides.capture(reduced, stage.managed_output.stdout),
                    self.overrides.capture(reduced, stage.managed_output.stderr),
                ]
            })
            .collect();
        let last_index = self.stages.len() - 1;
        if self
            .stages
            .iter()
            .zip(&captures)
            .enumerate()
            .any(|(index, (stage, &capture))| {
                stage_can_abort(stage, index == last_index, mode, capture)
            })
        {
            config = config.isolate_process_tree(true);
        }
        (config, captures)
    }

    fn spawn_stages(
        &mut self,
        supervisor: &mut Supervisor,
        mode: Mode,
        captures: Vec<[CaptureConfig; 2]>,
    ) -> Result<(), Error> {
        let last_index = self.stages.len() - 1;
        let mut pipe = None;
        for (index, capture) in captures.into_iter().enumerate() {
            supervisor.check(&self.stages, index)?;
            self.stages[index].fire_hooks();
            supervisor.check(&self.stages, index)?;
            let stage = &mut self.stages[index];
            let last = index == last_index;
            let (command, merge) = configure(stage, pipe.take(), index == 0, last, mode);
            pipe = supervisor.spawn(command, stage, last, merge, capture)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Capture,
    Inherit,
    Exec,
    Quiet,
    Status,
}

fn merges_stderr(stage: &Command, last: bool, mode: Mode) -> bool {
    stage.managed_output.merge_stderr
        && !stage.has_explicit_stdout()
        && !(mode == Mode::Quiet || (mode == Mode::Inherit && last))
}

fn stage_can_abort(
    stage: &Command,
    last: bool,
    mode: Mode,
    [stdout, stderr]: [CaptureConfig; 2],
) -> bool {
    if matches!(mode, Mode::Status | Mode::Quiet) || (mode == Mode::Inherit && last) {
        return false;
    }
    let merge = merges_stderr(stage, last, mode);
    // Explicit Stdio cannot be inspected before spawn and may be piped.
    let captures_stdout = last && (merge || mode != Mode::Exec || stage.has_explicit_stdout());
    let captures_stderr = !merge && (mode != Mode::Exec || stage.has_explicit_stderr());
    (captures_stdout && stdout.aborts()) || (captures_stderr && stderr.aborts())
}

fn configure(
    stage: &mut Command,
    upstream: Option<Stdio>,
    first: bool,
    last: bool,
    mode: Mode,
) -> (ProcessCommand, bool) {
    let mut command = stage.process_command();
    let merge = merges_stderr(stage, last, mode);
    let (stdin, stdout, stderr) = (stage.take_stdin(), stage.take_stdout(), stage.take_stderr());
    let input = |default: fn() -> Stdio| stdin.or(upstream).unwrap_or_else(default);
    let inherited_or_eof: fn() -> Stdio = if first { Stdio::inherit } else { Stdio::null };
    let (stdin, stdout, stderr) = match mode {
        Mode::Quiet => (Stdio::null(), Stdio::null(), Stdio::null()),
        Mode::Capture => (
            input(Stdio::null),
            stdout.unwrap_or_else(Stdio::piped),
            stderr.unwrap_or_else(Stdio::piped),
        ),
        Mode::Inherit if last => (input(inherited_or_eof), Stdio::inherit(), Stdio::inherit()),
        Mode::Inherit => (
            input(inherited_or_eof),
            stdout.unwrap_or_else(Stdio::piped),
            stderr.unwrap_or_else(Stdio::piped),
        ),
        Mode::Exec | Mode::Status => {
            let default_stdout: fn() -> Stdio = if last { Stdio::inherit } else { Stdio::piped };
            (
                input(inherited_or_eof),
                stdout.unwrap_or_else(default_stdout),
                stderr.unwrap_or_else(Stdio::inherit),
            )
        }
    };
    command.stdin(stdin);
    if !merge {
        command.stdout(stdout).stderr(stderr);
    }
    (command, merge)
}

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
