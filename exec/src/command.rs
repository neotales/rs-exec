//! A single process: owned, chainable, modelled after [`std::process::Command`], and started without a shell.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as ProcessCommand, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use crate::defaults::{CommandDefaults, OutputLimitPolicy, Override};
use crate::error::Error;
use crate::log::{
    CommandView, Hook, LoggerHandle, LoggerList, add_instance_logger, global_hooks,
    has_global_loggers,
};
use crate::output::{Output, Stage};
use crate::pipeline::{ManagedChild, Pipeline, wait_single_with_timeout};

/// An iterator over the arguments of a [`Command`], returned by [`Command::get_args`].
#[derive(Clone, Debug)]
pub struct CommandArgs<'a>(std::slice::Iter<'a, OsString>);

impl<'a> Iterator for CommandArgs<'a> {
    type Item = &'a OsStr;

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(OsString::as_os_str)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl ExactSizeIterator for CommandArgs<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }
}

impl DoubleEndedIterator for CommandArgs<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.0.next_back().map(OsString::as_os_str)
    }
}

/// An iterator over the explicit environment changes of a [`Command`], returned by [`Command::get_envs`].
#[derive(Clone, Debug)]
pub struct CommandEnvs<'a>(std::slice::Iter<'a, (OsString, Option<OsString>)>);

impl<'a> Iterator for CommandEnvs<'a> {
    type Item = (&'a OsStr, Option<&'a OsStr>);

    fn next(&mut self) -> Option<Self::Item> {
        self.0
            .next()
            .map(|(key, value)| (key.as_os_str(), value.as_deref()))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl ExactSizeIterator for CommandEnvs<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }
}

impl DoubleEndedIterator for CommandEnvs<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.0
            .next_back()
            .map(|(key, value)| (key.as_os_str(), value.as_deref()))
    }
}

/// A program and the arguments, environment, stdio, and working directory it will run with.
///
/// Methods mirror [`std::process::Command`] (`arg`, `args`, `env`, `envs`, `env_remove`,
/// `env_clear`, `current_dir`, `stdin`, `stdout`, `stderr`, `get_program`, `get_args`,
/// `get_envs`, `get_env`, `get_current_dir`, `spawn`, `status`, `output`) with owned, chainable
/// builders. Additional helpers ([`Command::parse`], [`Command::exec`], [`Command::run`],
/// [`Command::quiet`], [`Command::pipe`], [`Command::add_logger`]) layer on top.
///
/// The program is not resolved here. The operating system resolves it when the process starts, so
/// [`Command::get_program`] reports exactly what the caller set and a logging hook sees the same
/// name.
pub struct Command {
    program: OsString,
    arguments: Vec<OsString>,
    environment: Vec<(OsString, Option<OsString>)>,
    env_index: HashMap<OsString, usize>,
    env_cleared: bool,
    working_directory: Option<PathBuf>,
    stdin: Option<Stdio>,
    stdout: Option<Stdio>,
    stderr: Option<Stdio>,
    stdout_sink: Option<Box<dyn io::Write + Send + Sync>>,
    stderr_sink: Option<Box<dyn io::Write + Send + Sync>>,
    max_output_bytes: Override<usize>,
    output_limit_policy: Option<OutputLimitPolicy>,
    isolate_process_tree: Option<bool>,
    timeout: Override<Duration>,
    ignore_defaults: bool,
    loggers: Option<LoggerList>,
    logging_disabled: bool,
    temporary_file: Option<PathBuf>,
    #[cfg(windows)]
    raw_arg_indices: Vec<usize>,
}

/// A [`Command`] converted for direct spawning through
/// `std::process::Command`, produced by
/// [`Command::try_into_std_for_spawn`].
///
/// The std command carries the exact program, arguments (including any
/// Windows raw-argument markers), environment, working directory, and
/// configured stdio of the consumed `Command`. Nothing about this crate's
/// timeout, process-tree isolation, capture limits, or global defaults
/// transfers to it — conversions that would silently lose an effective
/// policy are rejected instead (see
/// [`UnsupportedConversion`](crate::UnsupportedConversion)).
/// [`temporary_file`](Command::temp_file) metadata is returned alongside
/// the command as caller-owned data; conversion never deletes it, and the
/// caller may explicitly discard it.
#[derive(Debug)]
pub struct PreparedSpawn {
    /// The standard command, ready to hand to a spawner such as
    /// `process_wrap`. Logging hooks already fired for this conversion;
    /// modifying the command afterwards is not logged, and each spawn of
    /// it is not intercepted.
    pub command: std::process::Command,
    /// Caller-owned temporary-file metadata copied from
    /// [`Command::with_temp_file`], if any. Never deleted by conversion.
    pub temporary_file: Option<PathBuf>,
}

impl PreparedSpawn {
    /// Splits the result into the std command and its temporary-file
    /// metadata.
    #[must_use]
    pub fn into_parts(self) -> (std::process::Command, Option<PathBuf>) {
        (self.command, self.temporary_file)
    }
}

impl std::fmt::Debug for Command {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Command")
            .field("program", &self.program)
            .field("arguments", &self.arguments)
            .field("env_cleared", &self.env_cleared)
            .field("working_directory", &self.working_directory)
            .field("max_output_bytes", &self.max_output_bytes)
            .field("output_limit_policy", &self.output_limit_policy)
            .field("isolate_process_tree", &self.isolate_process_tree)
            .field("timeout", &self.timeout)
            .field("has_stdout_sink", &self.stdout_sink.is_some())
            .field("has_stderr_sink", &self.stderr_sink.is_some())
            .field("ignore_defaults", &self.ignore_defaults)
            .field("logging_disabled", &self.logging_disabled)
            .field("temporary_file", &self.temporary_file)
            .finish_non_exhaustive()
    }
}

impl Command {
    /// Creates a command for `program`.
    #[must_use]
    pub fn new(program: impl AsRef<OsStr>) -> Self {
        Self {
            program: program.as_ref().to_os_string(),
            arguments: Vec::new(),
            environment: Vec::new(),
            env_index: HashMap::new(),
            env_cleared: false,
            working_directory: None,
            stdin: None,
            stdout: None,
            stderr: None,
            stdout_sink: None,
            stderr_sink: None,
            max_output_bytes: Override::Inherit,
            output_limit_policy: None,
            isolate_process_tree: None,
            timeout: Override::Inherit,
            ignore_defaults: false,
            loggers: None,
            logging_disabled: false,
            temporary_file: None,
            #[cfg(windows)]
            raw_arg_indices: Vec::new(),
        }
    }

    /// Splits `command` into a program and arguments, without a shell.
    ///
    /// Quoting is handled by [`neotales_args::split()`]; `$HOME`, `$(...)`, `|` and `>` stay ordinary
    /// characters and are never expanded or interpreted.
    ///
    /// # Errors
    ///
    /// Returns [`Error::EmptyCommand`] when `command` contains no program name.
    pub fn parse(command: &str) -> Result<Self, Error> {
        let mut tokens = neotales_args::split(command).into_iter();
        let program = tokens.next().ok_or(Error::EmptyCommand)?;
        Ok(Self::new(program).args(tokens))
    }

    /// Appends one argument.
    #[must_use]
    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.arguments.push(arg.as_ref().to_os_string());
        self
    }

    /// Appends several arguments, in order.
    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.arguments
            .extend(args.into_iter().map(|arg| arg.as_ref().to_os_string()));
        self
    }

    /// Appends a raw Windows argument verbatim without quoting or escaping, matching
    /// [`std::os::windows::process::CommandExt::raw_arg`].
    #[cfg(windows)]
    #[must_use]
    pub fn raw_arg(mut self, text_to_append_as_is: impl AsRef<OsStr>) -> Self {
        let index = self.arguments.len();
        self.arguments
            .push(text_to_append_as_is.as_ref().to_os_string());
        self.raw_arg_indices.push(index);
        self
    }

    /// Inserts or updates an environment variable mapping for this process only.
    #[must_use]
    pub fn env(mut self, key: impl AsRef<OsStr>, val: impl AsRef<OsStr>) -> Self {
        self.set_env(key.as_ref(), val.as_ref());
        self
    }

    /// Inserts or updates multiple environment variable mappings for this process only.
    #[must_use]
    pub fn envs<I, K, V>(mut self, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        let iter = vars.into_iter();
        let (lower, _) = iter.size_hint();
        if lower > 0 {
            self.environment.reserve(lower);
            self.env_index.reserve(lower);
        }
        for (key, val) in iter {
            self.set_env(key.as_ref(), val.as_ref());
        }
        self
    }

    /// Removes an environment variable mapping for this process only.
    #[must_use]
    pub fn env_remove(mut self, key: impl AsRef<OsStr>) -> Self {
        let key = key.as_ref();
        let norm = env_lookup_key(key);
        if self.env_cleared {
            if let Some(removed_idx) = self.env_index.remove(&norm) {
                self.environment.remove(removed_idx);
                for idx in self.env_index.values_mut() {
                    if *idx > removed_idx {
                        *idx -= 1;
                    }
                }
            }
        } else if let Some(&idx) = self.env_index.get(&norm) {
            self.environment[idx].1 = None;
        } else {
            let idx = self.environment.len();
            self.environment.push((key.to_os_string(), None));
            self.env_index.insert(norm, idx);
        }
        self
    }

    /// Clears the entire environment map for the child process.
    #[must_use]
    pub fn env_clear(mut self) -> Self {
        self.env_cleared = true;
        self.environment.clear();
        self.env_index.clear();
        self
    }

    /// Sets the working directory for this process only.
    #[must_use]
    pub fn current_dir(mut self, dir: impl AsRef<Path>) -> Self {
        self.working_directory = Some(dir.as_ref().to_path_buf());
        self
    }

    /// Configures the child process's standard input handle.
    #[must_use]
    pub fn stdin<T: Into<Stdio>>(mut self, cfg: T) -> Self {
        self.stdin = Some(cfg.into());
        self
    }

    /// Configures the child process's standard output handle.
    ///
    /// Calling this clears any output sink set with [`Command::stdout_sink`]:
    /// the last of the two setters wins.
    #[must_use]
    pub fn stdout<T: Into<Stdio>>(mut self, cfg: T) -> Self {
        self.stdout = Some(cfg.into());
        self.stdout_sink = None;
        self
    }

    /// Configures the child process's standard error handle.
    ///
    /// Calling this clears any stderr sink set with [`Command::stderr_sink`]:
    /// the last of the two setters wins.
    #[must_use]
    pub fn stderr<T: Into<Stdio>>(mut self, cfg: T) -> Self {
        self.stderr = Some(cfg.into());
        self.stderr_sink = None;
        self
    }

    /// Routes this process's standard output to a supervised sink writer
    /// instead of inheriting, capturing, or piping it to a sink file handle.
    ///
    /// Calling this clears any [`Command::stdout`] configuration: the last
    /// setter wins. The writer must be [`Sync`](std::marker::Sync) so that
    /// `Command` itself stays `Sync`.
    ///
    /// Honored by [`Command::exec`] and [`Command::output`] (in both, the
    /// captured bytes for a sink stream are empty). Rejected with
    /// [`Error::Sink`](crate::Error::Sink) by [`Command::spawn`] and
    /// [`Command::status`], which return raw handles and cannot supervise
    /// sink workers. Overridden — the writer is dropped unwritten — by the
    /// forced inherited/null streams of [`Command::run`] and
    /// [`Command::quiet`] on the last stage. In a pipeline, a middle
    /// stage's sink wins over wiring its stdout to the next stage, whose
    /// stdin then sees EOF.
    ///
    /// Supervision contract: the child receives a pipe; a worker owned by
    /// the execution concurrently copies chunks to the writer with
    /// `write_all`, flushes it at EOF, and counts as an active reader for
    /// timeouts — a deadline therefore applies through pipe EOF, including
    /// when a descendant holds the pipe after the leader exits. Every sink
    /// worker is joined before the execution returns, so nothing writes
    /// after return; in exchange, a writer whose `write` blocks
    /// uninterruptibly, or an escaped descendant outside the killed process
    /// tree holding the pipe, can delay the return past the deadline: it is
    /// a cleanup trigger, not a hard return-time bound. A write, read or
    /// flush failure (including a panicking writer, caught inside the
    /// worker) terminates the execution promptly and is reported as
    /// [`Error::Sink`](crate::Error::Sink). Sink bytes are streamed, not
    /// retained, so [`Command::max_output_bytes`] does not apply to a sink
    /// stream. At most [`MAX_SINK_STREAMS`](crate::MAX_SINK_STREAMS) sink
    /// streams may be configured per execution — a per-execution cap, not a
    /// process-wide one — validated before any process starts.
    #[must_use]
    pub fn stdout_sink(mut self, sink: impl io::Write + Send + Sync + 'static) -> Self {
        self.stdout = None;
        self.stdout_sink = Some(Box::new(sink));
        self
    }

    /// Routes this process's standard error to a supervised sink writer.
    ///
    /// The semantics are exactly those of [`Command::stdout_sink`], applied
    /// to stderr.
    #[must_use]
    pub fn stderr_sink(mut self, sink: impl io::Write + Send + Sync + 'static) -> Self {
        self.stderr = None;
        self.stderr_sink = Some(Box::new(sink));
        self
    }

    /// Limits the number of captured bytes retained per stream (`stdout` or `stderr`).
    ///
    /// By default excess bytes continue to be drained and discarded so child processes cannot
    /// deadlock on full pipes; see [`Command::output_limit_policy`] and
    /// [`Command::fail_on_output_limit`] to abort on overflow instead.
    #[must_use]
    pub const fn max_output_bytes(mut self, limit: usize) -> Self {
        self.max_output_bytes = Override::Set(limit);
        self
    }

    /// Removes any captured-byte limit for this command, overriding any global default from
    /// [`crate::set_defaults`].
    #[must_use]
    pub const fn no_output_limit(mut self) -> Self {
        self.max_output_bytes = Override::Clear;
        self
    }

    /// Controls whether exceeding `max_output_bytes` truncates output or aborts the process.
    #[must_use]
    pub const fn output_limit_policy(mut self, policy: OutputLimitPolicy) -> Self {
        self.output_limit_policy = Some(policy);
        self
    }

    /// Convenience helper setting [`OutputLimitPolicy::Abort`] when `fail` is `true` and
    /// [`OutputLimitPolicy::Truncate`] when `fail` is `false`.
    #[must_use]
    pub const fn fail_on_output_limit(mut self, fail: bool) -> Self {
        self.output_limit_policy = Some(if fail {
            OutputLimitPolicy::Abort
        } else {
            OutputLimitPolicy::Truncate
        });
        self
    }

    /// Configures whether this command runs inside an isolated process group (Unix) or job object
    /// (Windows) so cleanup kills the entire descendant tree.
    #[must_use]
    pub const fn isolate_process_tree(mut self, isolate: bool) -> Self {
        self.isolate_process_tree = Some(isolate);
        self
    }

    /// Limits total execution time for this command, killing the process tree and returning
    /// [`Error::TimedOut`] if exceeded.
    #[must_use]
    pub const fn timeout(mut self, duration: Duration) -> Self {
        self.timeout = Override::Set(duration);
        self
    }

    /// Clears any execution timeout for this command, overriding any global default from
    /// [`crate::set_defaults`].
    #[must_use]
    pub const fn no_timeout(mut self) -> Self {
        self.timeout = Override::Clear;
        self
    }

    /// Ignores application-wide defaults configured via [`crate::set_defaults`] for this command.
    #[must_use]
    pub const fn ignore_defaults(mut self) -> Self {
        self.ignore_defaults = true;
        self
    }

    /// Attaches a logging hook to this command and returns a handle that can detach it.
    ///
    /// Instance hooks run in registration order before any global hooks registered with
    /// [`crate::add_logger`].
    #[must_use]
    pub fn add_logger(
        &mut self,
        hook: impl Fn(&CommandView) + Send + Sync + 'static,
    ) -> LoggerHandle {
        let list = self
            .loggers
            .get_or_insert_with(|| Arc::new(Mutex::new(Vec::new())));
        add_instance_logger(list, Arc::new(hook))
    }

    /// Suppresses this command's hooks and all global hooks.
    #[must_use]
    pub fn disable_logger(mut self) -> Self {
        self.logging_disabled = true;
        self
    }

    /// Returns the program that was configured for this command.
    #[must_use]
    pub fn get_program(&self) -> &OsStr {
        &self.program
    }

    /// Returns an iterator of the arguments that will be passed to the program.
    #[must_use]
    pub fn get_args(&self) -> CommandArgs<'_> {
        CommandArgs(self.arguments.iter())
    }

    /// Returns an iterator of the explicitly configured environment variable changes.
    #[must_use]
    pub fn get_envs(&self) -> CommandEnvs<'_> {
        CommandEnvs(self.environment.iter())
    }

    /// Returns the explicit value set for `key` on this command, if any.
    #[must_use]
    pub fn get_env(&self, key: impl AsRef<OsStr>) -> Option<&OsStr> {
        let norm = env_lookup_key(key.as_ref());
        let &idx = self.env_index.get(&norm)?;
        self.environment.get(idx)?.1.as_deref()
    }

    /// Returns the working directory configured for this command, if any.
    #[must_use]
    pub fn get_current_dir(&self) -> Option<&Path> {
        self.working_directory.as_deref()
    }

    /// The temporary file this command was built from, when a script runtime wrote one.
    #[must_use]
    pub fn temp_file(&self) -> Option<&Path> {
        self.temporary_file.as_deref()
    }

    /// Records the temporary file this command was built from.
    ///
    /// A script runtime that materialises source on disk sets this so the caller can name it. The
    /// crate never deletes the file.
    #[must_use]
    pub fn with_temp_file(mut self, path: PathBuf) -> Self {
        self.temporary_file = Some(path);
        self
    }

    /// Converts this command into a [`PreparedSpawn`] for direct spawning
    /// through `std::process::Command` (for example by `process_wrap`
    /// under a job object or process group this crate does not own).
    ///
    /// Conversion validates first, then fires logging hooks exactly once,
    /// then builds the std command with the exact program, argument order
    /// (including Windows raw-argument markers), environment clear/set/
    /// removal semantics, working directory, and configured stdio. Unset
    /// stdio keeps std defaults. No process starts during conversion.
    ///
    /// The conversion — not the eventual std spawn — is the hook event:
    /// instance hooks run in registration order, then global hooks in
    /// registration order, with the usual snapshot semantics (and no
    /// firing at all when logging is disabled). Hooks therefore fire once
    /// per successful conversion even if the returned command is dropped,
    /// modified, fails to spawn, or is spawned repeatedly; later std
    /// spawns cannot be intercepted. Call this immediately before handing
    /// the std command to its spawner, avoid changing the logged
    /// program/args/cwd afterwards, and spawn it once. A hook panic
    /// propagates and the conversion does not complete.
    ///
    /// A std command enforces none of this crate's supervision, so
    /// incompatible effective configuration is rejected before any hook
    /// fires, with [`Error::UnsupportedConversion`]: an active stdout or
    /// stderr sink (a sink replaced via last-setter-wins is not active),
    /// an effective timeout, an effective output limit (an abort policy
    /// with no effective limit is inert and never rejects), or effective
    /// process-tree isolation. "Effective" resolves explicit overrides
    /// over global defaults, honoring [`Command::ignore_defaults`]: an
    /// embedder that wants the historical raw-spawn behavior — global
    /// defaults ignored, as [`Command::spawn`] has always behaved — calls
    /// `ignore_defaults()` itself before conversion; this conversion
    /// never silently discards a policy the caller actually set.
    ///
    /// On error the command is consumed and dropped (its stdio handles
    /// close, any sink writer drops unwritten); ownership is not returned
    /// and the conversion cannot be retried. On success this command's
    /// instance loggers are detached with it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnsupportedConversion`] naming the exact
    /// incompatible sink or effective policy. No hook fires on rejection.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use neotales_exec::Command;
    ///
    /// let prepared = Command::new("echo")
    ///     .arg("hello")
    ///     .try_into_std_for_spawn()
    ///     .expect("plain command converts");
    /// assert_eq!(prepared.command.get_program(), "echo");
    /// assert_eq!(prepared.temporary_file, None);
    /// ```
    pub fn try_into_std_for_spawn(mut self) -> Result<PreparedSpawn, Error> {
        self.validate_spawn_conversion()?;
        self.fire_hooks();
        let temporary_file = self.temporary_file.take();
        let command = self.build_process_command_with_stdio();
        Ok(PreparedSpawn {
            command,
            temporary_file,
        })
    }

    /// Rejects state a std command cannot represent, in documented order:
    /// stdout sink, stderr sink, effective timeout, effective output
    /// limit, effective isolation.
    fn validate_spawn_conversion(&self) -> Result<(), Error> {
        let reject = |reason: crate::error::UnsupportedConversion| {
            Err(Error::UnsupportedConversion {
                program: self.program.clone(),
                reason,
            })
        };
        if self.stdout_sink.is_some() {
            return reject(crate::error::UnsupportedConversion::StdoutSink);
        }
        if self.stderr_sink.is_some() {
            return reject(crate::error::UnsupportedConversion::StderrSink);
        }
        let base = if self.ignore_defaults {
            CommandDefaults::default()
        } else {
            crate::defaults()
        };
        if let Some(timeout) = self.timeout.resolve(base.get_timeout()) {
            return reject(crate::error::UnsupportedConversion::Timeout(timeout));
        }
        if let Some(limit) = self.max_output_bytes.resolve(base.get_max_output_bytes()) {
            let policy = self
                .output_limit_policy
                .unwrap_or_else(|| base.get_output_limit_policy());
            return reject(crate::error::UnsupportedConversion::OutputLimit { limit, policy });
        }
        if self
            .isolate_process_tree
            .unwrap_or_else(|| base.get_isolate_process_tree())
        {
            return reject(crate::error::UnsupportedConversion::Isolation);
        }
        Ok(())
    }

    /// Executes the command as a child process, returning a handle to it.
    ///
    /// By default, stdin, stdout, and stderr are inherited from the parent unless configured with
    /// [`Command::stdin`], [`Command::stdout`], or [`Command::stderr`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Spawn`] when the program cannot start. Returns
    /// [`Error::Sink`](crate::Error::Sink) with an unsupported-operation
    /// source, without starting a process, when this command carries an
    /// output sink: a raw [`Child`] cannot own or supervise sink workers.
    pub fn spawn(mut self) -> Result<Child, Error> {
        if let Some(error) = self.unsupported_sink_error() {
            return Err(error);
        }
        self.fire_hooks();
        let mut command = self.build_process_command_with_stdio();
        command.spawn().map_err(|source| Error::Spawn {
            program: self.program,
            source,
        })
    }

    /// Executes a command as a child process, waiting for it to finish and collecting its status.
    ///
    /// By default, stdin, stdout, and stderr are inherited from the parent unless configured with
    /// [`Command::stdin`], [`Command::stdout`], or [`Command::stderr`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Spawn`] when the program cannot start and [`Error::Wait`] when its status
    /// cannot be collected. Returns [`Error::Sink`](crate::Error::Sink) with
    /// an unsupported-operation source, without starting a process, when
    /// this command carries an output sink; use [`Command::exec`] or
    /// [`Command::output`] for supervised sinks.
    pub fn status(mut self) -> Result<ExitStatus, Error> {
        if let Some(error) = self.unsupported_sink_error() {
            return Err(error);
        }
        self.fire_hooks();
        let mut command = self.build_process_command_with_stdio();
        let mut child = command.spawn().map_err(|source| Error::Spawn {
            program: self.program.clone(),
            source,
        })?;

        let mut drainers: Vec<JoinHandle<()>> = Vec::new();
        if let Some(out) = child.stdout.take() {
            match spawn_drain(out) {
                Ok(handle) => drainers.push(handle),
                Err(source) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Error::Spawn {
                        program: self.program,
                        source,
                    });
                }
            }
        }
        if let Some(err) = child.stderr.take() {
            match spawn_drain(err) {
                Ok(handle) => drainers.push(handle),
                Err(source) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    for handle in drainers {
                        let _ = handle.join();
                    }
                    return Err(Error::Spawn {
                        program: self.program,
                        source,
                    });
                }
            }
        }

        let status = child.wait().map_err(|source| Error::Wait {
            program: self.program,
            source,
        });
        for handle in drainers {
            let _ = handle.join();
        }
        status
    }

    /// Captures stdout and stderr and inherits nothing.
    ///
    /// Standard input defaults to empty unless configured with [`Command::stdin`], so a program
    /// that reads it sees end of file immediately. A stream with a sink set
    /// via [`Command::stdout_sink`] or [`Command::stderr_sink`] is routed to
    /// that sink instead of being captured (its captured bytes stay empty).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Spawn`] when the program cannot start, [`Error::Wait`] when its status
    /// cannot be collected, [`Error::OutputTooLarge`] when [`OutputLimitPolicy::Abort`] triggers,
    /// [`Error::TimedOut`] when a timeout expires, and [`Error::Terminated`] when a signal killed
    /// it.
    pub fn output(self) -> Result<Output, Error> {
        Pipeline::new(vec![self]).output()
    }

    /// Runs the command without overriding stdin, stdout, or stderr.
    ///
    /// Uses [`std::process::Command`] defaults (inherited) or whatever the caller explicitly set
    /// via [`Command::stdin`], [`Command::stdout`], and [`Command::stderr`]. If stdout or stderr
    /// was configured as [`Stdio::piped()`], its bytes are drained and returned in [`Output`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Spawn`] when the program cannot start, [`Error::Wait`] when its status
    /// cannot be collected, [`Error::OutputTooLarge`] when [`OutputLimitPolicy::Abort`] triggers,
    /// [`Error::TimedOut`] when a timeout expires, and [`Error::Terminated`] when a signal killed
    /// it.
    pub fn exec(self) -> Result<Output, Error> {
        Pipeline::new(vec![self]).exec()
    }

    /// Enforces inherited stdout and stderr and defaults stdin to inherited unless configured
    /// with [`Command::stdin`], while still reporting the exit code.
    ///
    /// Any prior [`Command::stdout`] or [`Command::stderr`] configuration is overridden to
    /// [`Stdio::inherit()`]. The captured buffers in the returned [`Output`] are empty, because the
    /// bytes went to the terminal rather than to this crate. A sink set on
    /// the last stage is likewise overridden and dropped unwritten; sinks
    /// on earlier stages are honored. Use [`Command::exec`] to force
    /// inherited streams without discarding sinks.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Spawn`] when the program cannot start, [`Error::Wait`] when its status
    /// cannot be collected, [`Error::OutputTooLarge`] when [`OutputLimitPolicy::Abort`] triggers,
    /// [`Error::TimedOut`] when a timeout expires, and [`Error::Terminated`] when a signal killed
    /// it.
    pub fn run(self) -> Result<Output, Error> {
        Pipeline::new(vec![self]).run()
    }

    /// Discards stdin, stdout and stderr, and still reports the exit code.
    ///
    /// Any configured output sink is dropped unwritten, like every other
    /// stream configuration this method discards.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Spawn`] when the program cannot start, [`Error::Wait`] when its status
    /// cannot be collected, [`Error::TimedOut`] when the configured timeout expires, and
    /// [`Error::Terminated`] when a signal killed it.
    pub fn quiet(self) -> Result<Output, Error> {
        let started_at = SystemTime::now();
        self.fire_hooks();

        let base = if self.ignore_defaults {
            CommandDefaults::default()
        } else {
            crate::defaults()
        };
        let isolate = self
            .isolate_process_tree
            .unwrap_or_else(|| base.get_isolate_process_tree());
        let timeout = self.timeout.resolve(base.get_timeout());

        let mut command = self.process_command();
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let mut child =
            ManagedChild::spawn(command, isolate || timeout.is_some()).map_err(|source| {
                Error::Spawn {
                    program: self.program.clone(),
                    source,
                }
            })?;
        let status = wait_single_with_timeout(&mut child, &self.program, timeout)?;
        let code = status.code().ok_or_else(|| Error::Terminated {
            program: self.program.clone(),
        })?;

        let stage = Stage {
            program: self.program.clone(),
            args: self.arguments.clone(),
            status,
            code,
            stdout: Vec::new(),
            stderr: Vec::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        };

        Ok(Output {
            stdout: Vec::new(),
            stderr: Vec::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            status,
            code,
            program: self.program,
            args: self.arguments,
            started_at,
            ended_at: SystemTime::now(),
            stages: vec![stage],
        })
    }

    /// Starts a pipeline with this command as the first stage.
    #[must_use]
    pub fn pipe(self, next: Self) -> Pipeline {
        Pipeline::new(vec![self, next])
    }

    /// Parses `command` and appends it as the second stage of a pipeline.
    ///
    /// # Errors
    ///
    /// Returns [`Error::EmptyCommand`] when `command` contains no program name.
    pub fn pipe_parse(self, command: &str) -> Result<Pipeline, Error> {
        let next = Self::parse(command)?;
        Ok(self.pipe(next))
    }

    fn set_env(&mut self, key: &OsStr, val: &OsStr) {
        let norm = env_lookup_key(key);
        if let Some(&idx) = self.env_index.get(&norm) {
            self.environment[idx].1 = Some(val.to_os_string());
        } else {
            let idx = self.environment.len();
            self.environment
                .push((key.to_os_string(), Some(val.to_os_string())));
            self.env_index.insert(norm, idx);
        }
    }

    pub(crate) const fn output_limit_override(&self) -> Override<usize> {
        self.max_output_bytes
    }

    pub(crate) const fn output_limit_policy_override(&self) -> Option<OutputLimitPolicy> {
        self.output_limit_policy
    }

    pub(crate) const fn isolate_process_tree_override(&self) -> Option<bool> {
        self.isolate_process_tree
    }

    pub(crate) const fn timeout_override(&self) -> Override<Duration> {
        self.timeout
    }

    pub(crate) const fn ignores_defaults(&self) -> bool {
        self.ignore_defaults
    }

    pub(crate) fn take_stdin(&mut self) -> Option<Stdio> {
        self.stdin.take()
    }

    pub(crate) fn take_stdout(&mut self) -> Option<Stdio> {
        self.stdout.take()
    }

    pub(crate) fn take_stderr(&mut self) -> Option<Stdio> {
        self.stderr.take()
    }

    pub(crate) fn take_stdout_sink(&mut self) -> Option<Box<dyn io::Write + Send + Sync>> {
        self.stdout_sink.take()
    }

    pub(crate) fn take_stderr_sink(&mut self) -> Option<Box<dyn io::Write + Send + Sync>> {
        self.stderr_sink.take()
    }

    /// How many sink streams this command carries (0, 1, or 2).
    pub(crate) fn sink_count(&self) -> usize {
        usize::from(self.stdout_sink.is_some()) + usize::from(self.stderr_sink.is_some())
    }

    /// The first sink stream present, for budget and support errors.
    pub(crate) fn first_sink_stream(&self) -> Option<crate::error::OutputStream> {
        if self.stdout_sink.is_some() {
            Some(crate::error::OutputStream::Stdout)
        } else if self.stderr_sink.is_some() {
            Some(crate::error::OutputStream::Stderr)
        } else {
            None
        }
    }

    fn unsupported_sink_error(&self) -> Option<Error> {
        self.first_sink_stream().map(|stream| Error::Sink {
            stage: 0,
            program: self.program.clone(),
            stream,
            source: io::Error::new(
                io::ErrorKind::Unsupported,
                "output sinks require exec() or output() supervision",
            ),
        })
    }

    pub(crate) fn arguments_slice(&self) -> &[OsString] {
        &self.arguments
    }

    pub(crate) fn process_command(&self) -> ProcessCommand {
        let mut command = ProcessCommand::new(&self.program);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;

            if self.raw_arg_indices.is_empty() {
                command.args(&self.arguments);
            } else {
                for (index, arg) in self.arguments.iter().enumerate() {
                    if self.raw_arg_indices.binary_search(&index).is_ok() {
                        command.raw_arg(arg);
                    } else {
                        command.arg(arg);
                    }
                }
            }
        }
        #[cfg(not(windows))]
        {
            command.args(&self.arguments);
        }
        if self.env_cleared {
            command.env_clear();
        }
        for (key, value) in &self.environment {
            match value {
                Some(val) => {
                    command.env(key, val);
                }
                None => {
                    command.env_remove(key);
                }
            }
        }
        if let Some(directory) = &self.working_directory {
            command.current_dir(directory);
        }
        command
    }

    fn build_process_command_with_stdio(&mut self) -> ProcessCommand {
        let mut command = self.process_command();
        if let Some(stdin) = self.stdin.take() {
            command.stdin(stdin);
        }
        if let Some(stdout) = self.stdout.take() {
            command.stdout(stdout);
        }
        if let Some(stderr) = self.stderr.take() {
            command.stderr(stderr);
        }
        command
    }

    pub(crate) fn fire_hooks(&self) {
        if self.logging_disabled {
            return;
        }

        let instance_hooks: Vec<Hook> = match &self.loggers {
            Some(list) => list
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .map(|entry| Arc::clone(&entry.hook))
                .collect(),
            None => Vec::new(),
        };

        let global = if has_global_loggers() {
            global_hooks()
        } else {
            Vec::new()
        };

        if instance_hooks.is_empty() && global.is_empty() {
            return;
        }

        let view = CommandView {
            program: self.program.clone(),
            args: self.arguments.clone(),
            current_dir: self.working_directory.clone(),
        };

        for hook in instance_hooks {
            hook(&view);
        }

        for hook in global {
            hook(&view);
        }
    }
}

fn spawn_drain<R: io::Read + Send + 'static>(mut reader: R) -> io::Result<JoinHandle<()>> {
    thread::Builder::new().spawn(move || {
        let _ = io::copy(&mut reader, &mut io::sink());
    })
}

#[cfg(any(windows, test))]
fn ascii_fold_u16(unit: u16) -> u16 {
    if (u16::from(b'A')..=u16::from(b'Z')).contains(&unit) {
        unit + u16::from(b'a' - b'A')
    } else {
        unit
    }
}

#[cfg(windows)]
fn env_lookup_key(key: &OsStr) -> OsString {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let units: Vec<u16> = key.encode_wide().map(ascii_fold_u16).collect();
    OsString::from_wide(&units)
}

#[cfg(not(windows))]
fn env_lookup_key(key: &OsStr) -> OsString {
    key.to_os_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_index_handles_updates_removals_and_clear() {
        let cmd = Command::new("echo")
            .env("A", "1")
            .env("B", "2")
            .env("A", "3")
            .env_remove("B");

        assert_eq!(cmd.get_env("A"), Some(OsStr::new("3")));
        assert_eq!(cmd.get_env("B"), None);
        assert_eq!(
            cmd.get_envs().collect::<Vec<_>>(),
            vec![
                (OsStr::new("A"), Some(OsStr::new("3"))),
                (OsStr::new("B"), None),
            ]
        );

        let cleared = Command::new("echo")
            .env_clear()
            .env("X", "1")
            .env("Y", "2")
            .env("Z", "3")
            .env_remove("X")
            .env("W", "4");

        assert_eq!(cleared.get_env("X"), None);
        assert_eq!(cleared.get_env("Y"), Some(OsStr::new("2")));
        assert_eq!(cleared.get_env("Z"), Some(OsStr::new("3")));
        assert_eq!(cleared.get_env("W"), Some(OsStr::new("4")));
        assert_eq!(
            cleared.get_envs().collect::<Vec<_>>(),
            vec![
                (OsStr::new("Y"), Some(OsStr::new("2"))),
                (OsStr::new("Z"), Some(OsStr::new("3"))),
                (OsStr::new("W"), Some(OsStr::new("4"))),
            ]
        );
    }

    #[test]
    fn ascii_fold_u16_folds_only_ascii_uppercase() {
        assert_eq!(ascii_fold_u16(u16::from(b'A')), u16::from(b'a'));
        assert_eq!(ascii_fold_u16(u16::from(b'Z')), u16::from(b'z'));
        assert_eq!(ascii_fold_u16(u16::from(b'a')), u16::from(b'a'));
        assert_eq!(ascii_fold_u16(u16::from(b'_')), u16::from(b'_'));
    }
}
