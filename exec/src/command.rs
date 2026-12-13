//! A single process: owned, chainable, modelled after [`std::process::Command`], and started without a shell.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as ProcessCommand, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::defaults::{CaptureOverrides, CommandDefaults, ExecutionOverrides, OutputLimitPolicy};
use crate::error::Error;
use crate::log::{
    CommandView, Hook, LoggerHandle, LoggerList, add_instance_logger, global_hooks,
    has_global_loggers,
};
use crate::output::Output;
use crate::pipeline::{Mode, Pipeline};

/// An iterator over the arguments of a [`Command`], returned by [`Command::get_args`].
#[derive(Clone)]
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
#[derive(Clone)]
pub struct CommandEnvs<'a>(std::slice::Iter<'a, (OsString, Option<OsString>)>);

impl fmt::Debug for CommandArgs<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CommandArgs")
            .field("remaining", &self.len())
            .finish()
    }
}

impl fmt::Debug for CommandEnvs<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CommandEnvs")
            .field("remaining", &self.len())
            .finish()
    }
}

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
    pub(crate) managed_output: ManagedOutput,
    overrides: ExecutionOverrides,
    loggers: Option<LoggerList>,
    logging_disabled: bool,
    inherit_exec_logger: bool,
    lookup_failure: Option<crate::ResolveError>,
    temporary_file: Option<PathBuf>,
    owned_temp: Option<OwnedTempFile>,
    #[cfg(windows)]
    raw_arg_indices: Vec<usize>,
}

#[derive(Default)]
pub(crate) struct ManagedOutput {
    pub(crate) merge_stderr: bool,
    pub(crate) stdout: CaptureOverrides,
    pub(crate) stderr: CaptureOverrides,
}

impl std::fmt::Debug for Command {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Command")
            .field("argument_count", &self.arguments.len())
            .field("environment_changes", &self.environment.len())
            .field("env_cleared", &self.env_cleared)
            .field("has_working_directory", &self.working_directory.is_some())
            .field("merge_stderr", &self.managed_output.merge_stderr)
            .field("overrides", &self.overrides)
            .field("logging_disabled", &self.logging_disabled)
            .field("has_temporary_file", &self.temp_file().is_some())
            .finish_non_exhaustive()
    }
}

impl Command {
    /// Creates a command for `program`.
    #[must_use]
    pub fn new(program: impl AsRef<OsStr>) -> Self {
        Self::new_owned(program.as_ref().to_os_string())
    }

    /// Creates a command, taking ownership of the program name without copying it.
    #[must_use]
    pub fn new_owned(program: OsString) -> Self {
        Self {
            program,
            arguments: Vec::new(),
            environment: Vec::new(),
            env_index: HashMap::new(),
            env_cleared: false,
            working_directory: None,
            stdin: None,
            stdout: None,
            stderr: None,
            managed_output: ManagedOutput::default(),
            overrides: ExecutionOverrides::default(),
            loggers: None,
            logging_disabled: false,
            inherit_exec_logger: true,
            lookup_failure: None,
            temporary_file: None,
            owned_temp: None,
            #[cfg(windows)]
            raw_arg_indices: Vec::new(),
        }
    }

    /// Splits `command` into a program and arguments, without a shell.
    ///
    /// Quoting is handled by [`neotales_args::try_split()`]; `$HOME`, `$(...)`, `|` and `>` stay ordinary
    /// characters and are never expanded or interpreted.
    ///
    /// # Errors
    ///
    /// Returns [`Error::EmptyCommand`] if there is no program name, or [`Error::Parse`] with the
    /// byte offset of an unterminated quote.
    pub fn parse(command: &str) -> Result<Self, Error> {
        let mut tokens = neotales_args::try_split(command)
            .map_err(Error::Parse)?
            .into_iter();
        let program = tokens
            .next()
            .filter(|name| !name.is_empty())
            .ok_or(Error::EmptyCommand)?;
        Ok(Self::new_owned(program.into()).args_owned(tokens.map(OsString::from)))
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

    /// Appends owned arguments without copying their buffers.
    #[must_use]
    pub fn args_owned(mut self, args: impl IntoIterator<Item = OsString>) -> Self {
        self.arguments.extend(args);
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
    ///
    /// Builder-side key lookup folds ASCII case on Windows. The OS applies native environment
    /// rules at spawn time.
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
    #[must_use]
    pub fn stdout<T: Into<Stdio>>(mut self, cfg: T) -> Self {
        self.stdout = Some(cfg.into());
        self
    }

    /// Configures the child process's standard error handle.
    #[must_use]
    pub fn stderr<T: Into<Stdio>>(mut self, cfg: T) -> Self {
        self.stderr = Some(cfg.into());
        self
    }

    /// Sets the fallback limit for bytes retained per captured stream (`stdout` or `stderr`).
    ///
    /// By default excess bytes continue to be drained and discarded so child processes cannot
    /// deadlock on full pipes; see [`Command::output_limit_policy`] and
    /// [`Command::fail_on_output_limit`] to abort on overflow instead.
    #[must_use]
    pub const fn max_output_bytes(mut self, limit: usize) -> Self {
        self.overrides.limit(Some(limit));
        self
    }

    /// Removes the fallback captured-byte limit for this command, overriding any global default
    /// from [`crate::set_defaults`]. Explicit stream limits still apply.
    #[must_use]
    pub const fn no_output_limit(mut self) -> Self {
        self.overrides.limit(None);
        self
    }

    /// Sets the fallback policy for captured streams without an explicit stream policy.
    #[must_use]
    pub const fn output_limit_policy(mut self, policy: OutputLimitPolicy) -> Self {
        self.overrides.policy(policy);
        self
    }

    /// Convenience helper setting [`OutputLimitPolicy::Abort`] when `fail` is `true` and
    /// [`OutputLimitPolicy::Truncate`] when `fail` is `false`.
    ///
    /// An effective aborting limit enables [process-tree isolation](Self::isolate_process_tree)
    /// only for streams that may be captured. An explicit [`Stdio`] may be a pipe.
    #[must_use]
    pub const fn fail_on_output_limit(self, fail: bool) -> Self {
        self.output_limit_policy(OutputLimitPolicy::from_abort(fail))
    }

    /// Sends stdout and stderr to one managed stdout pipe when enabled.
    ///
    /// The bytes share stdout's capture limit, or are forwarded together to the next pipeline
    /// stage. This replaces any stderr setting when using managed stdout. An explicit
    /// [`Self::stdout`] setting (even `Stdio::piped()`) keeps control of stdout and disables
    /// merging; leave stdout unset to request the shared pipe.
    ///
    /// Applies to managed execution ([`Self::output`], [`Self::exec`], [`Self::status`],
    /// [`Self::run`], [`Self::quiet`], and [`Pipeline`]). `exec` and `status` use the shared pipe
    /// instead of inheriting stdout when merging; `status` discards the drained bytes. `run` still
    /// inherits final output and `quiet` still discards it. Raw [`Self::spawn`] ignores this flag.
    #[must_use]
    pub fn merge_stderr(mut self, enabled: bool) -> Self {
        self.managed_output.merge_stderr = enabled;
        self
    }

    /// Sets the retained stdout byte limit (including merged stderr), overriding the fallback.
    /// A limit of zero retains no bytes. Does not limit pipeline transport.
    #[must_use]
    pub fn max_stdout_bytes(mut self, limit: usize) -> Self {
        self.managed_output.stdout.limit = Some(limit);
        self
    }

    /// Sets the retained stderr byte limit, overriding the fallback. A limit of zero retains no
    /// bytes. Does not apply when stderr is merged into stdout.
    #[must_use]
    pub fn max_stderr_bytes(mut self, limit: usize) -> Self {
        self.managed_output.stderr.limit = Some(limit);
        self
    }

    /// Overrides the fallback policy for stdout: `true` aborts on overflow, `false` truncates.
    ///
    /// Forwarded stdout does not trigger [isolation](Self::isolate_process_tree).
    /// An explicit [`Stdio`] on eligible final stdout may be a pipe and does count.
    #[must_use]
    pub fn fail_on_stdout_limit(mut self, enabled: bool) -> Self {
        self.managed_output.stdout.policy = Some(OutputLimitPolicy::from_abort(enabled));
        self
    }

    /// Overrides the fallback policy for stderr: `true` aborts on overflow, `false` truncates.
    ///
    /// Merged-away stderr does not trigger [isolation](Self::isolate_process_tree).
    /// An explicit [`Stdio`] on eligible unmerged stderr may be a pipe and does count.
    #[must_use]
    pub fn fail_on_stderr_limit(mut self, enabled: bool) -> Self {
        self.managed_output.stderr.policy = Some(OutputLimitPolicy::from_abort(enabled));
        self
    }

    /// Configures whether this command runs inside an isolated process group (Unix) or job object
    /// (Windows) so cleanup attempts to terminate descendants.
    ///
    /// A timeout or an aborting limit on any potentially captured stream enables isolation for
    /// all stages of managed execution, even if this option is `false`. Aborting limits do not
    /// count on merged-away stderr, non-final stdout, any stream in [`Self::quiet`] or
    /// [`Self::status`], final streams in [`Self::run`], or streams left inherited by
    /// [`Self::exec`]. For streams otherwise eligible for capture, explicit [`Stdio`] counts
    /// because safe Rust cannot tell before spawn whether it was set to [`Stdio::piped`].
    ///
    /// Windows jobs do not have kill-on-close enabled: `process-wrap` 10.0.2 does not expose it
    /// on the synchronous wrapper. On Unix, normal leader exit does not terminate descendants,
    /// and processes that leave the group are not contained.
    #[must_use]
    pub const fn isolate_process_tree(mut self, isolate: bool) -> Self {
        self.overrides.isolate(isolate);
        self
    }

    /// Limits total execution time. On expiry, cleanup attempts to terminate the process tree
    /// and returns [`Error::TimedOut`] or [`Error::CleanupIncomplete`]. The clock covers startup
    /// and pipe drain but cannot interrupt a synchronous spawn or logging hook. Cleanup has a
    /// separate finite grace period. See [`Self::isolate_process_tree`] for platform limits.
    #[must_use]
    pub const fn timeout(mut self, duration: Duration) -> Self {
        self.overrides.timeout(Some(duration));
        self
    }

    /// Clears any execution timeout for this command, overriding any global default from
    /// [`crate::set_defaults`].
    #[must_use]
    pub const fn no_timeout(mut self) -> Self {
        self.overrides.timeout(None);
        self
    }

    /// Uses an empty baseline for this stage instead of any global or supplied defaults.
    #[must_use]
    pub const fn ignore_defaults(mut self) -> Self {
        self.overrides.ignore_defaults();
        self
    }

    /// Uses a caller-owned baseline for this stage instead of global or pipeline defaults.
    ///
    /// Explicit command settings still win. [`Command::ignore_defaults`] takes precedence
    /// over this baseline.
    #[must_use]
    pub const fn with_defaults(mut self, defaults: CommandDefaults) -> Self {
        self.overrides.with_defaults(defaults);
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

    /// Controls global hooks for this command without affecting its instance hooks.
    /// Global hooks are inherited by default and receive unredacted command metadata.
    #[must_use]
    pub const fn inherit_exec_logger(mut self, inherit: bool) -> Self {
        self.inherit_exec_logger = inherit;
        self
    }

    /// Prevents this command from starting and reports the given lookup failure at execution.
    ///
    /// This allows infallible command builders to defer a failed executable lookup. The error's
    /// I/O kind is retained, but platform-specific details are not.
    #[must_use]
    pub fn with_lookup_failure(mut self, failure: crate::ResolveError) -> Self {
        self.lookup_failure = Some(failure);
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
        self.temporary_file
            .as_deref()
            .or_else(|| self.owned_temp.as_ref().map(|guard| guard.file.as_path()))
    }

    /// Records the temporary file this command was built from.
    ///
    /// This is metadata, not an ownership transfer. The crate does not delete a path supplied
    /// only through this method, and this method does not disarm an existing owned guard.
    #[must_use]
    pub fn with_temp_file(mut self, path: PathBuf) -> Self {
        self.temporary_file = Some(path);
        self
    }

    /// Takes ownership of a temporary file and its private directory.
    ///
    /// Use only with a newly created absolute file path directly inside an absolute directory
    /// under your exclusive control. Managed execution removes the file and then the empty
    /// directory after waiting, including on failure. Dropping an unused command attempts the
    /// same cleanup, without reporting filesystem errors. Other directory entries are not removed.
    #[must_use]
    pub fn with_owned_temp_file(
        mut self,
        file: impl Into<PathBuf>,
        private_dir: impl Into<PathBuf>,
    ) -> Self {
        self.owned_temp = Some(OwnedTempFile {
            file: file.into(),
            directory: private_dir.into(),
            file_removed: false,
            armed: true,
        });
        self.temporary_file = None;
        self
    }

    /// Disarms temporary-file cleanup and transfers responsibility to the caller.
    ///
    /// Save the path from [`Command::temp_file`] first. The caller must keep the file until the
    /// command no longer needs it and remove both it and its private directory when finished.
    #[must_use]
    pub fn persist_temp_file(mut self) -> Self {
        if let Some(guard) = self.owned_temp.take() {
            self.temporary_file = Some(guard.persist());
        }
        self
    }

    /// Executes the command as a raw child process, returning its standard handle.
    ///
    /// By default, stdin, stdout, and stderr are inherited from the parent unless configured with
    /// [`Command::stdin`], [`Command::stdout`], or [`Command::stderr`].
    /// The caller must manage pipe handles and wait for or kill the child. This method does not
    /// apply timeouts, output limits, or process-tree isolation.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidInput`] for malformed process fields, [`Error::Spawn`] when the
    /// process cannot start, or [`Error::OwnedTempFile`] unless owned cleanup is disarmed with
    /// [`Command::persist_temp_file`].
    pub fn spawn(mut self) -> Result<Child, Error> {
        self.validate()?;
        if self.owned_temp.is_some() {
            return Err(Error::OwnedTempFile);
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
    /// Standard I/O inherits by default. Explicit piped output is drained without retaining bytes,
    /// and piped stdin receives EOF. Timeouts and isolation apply, but capture limits do not.
    /// A signal is reported in the native status, not as [`Error::Terminated`].
    ///
    /// # Errors
    ///
    /// Returns an error if validation, startup, drain, wait, or timeout handling fails.
    pub fn status(self) -> Result<ExitStatus, Error> {
        Pipeline::new(vec![self])
            .execute(Mode::Status)
            .map(|output| output.status)
    }

    /// Captures stdout and stderr by default, while respecting explicit stdio handles.
    ///
    /// Standard input defaults to empty unless configured with [`Command::stdin`], so a program
    /// that reads it sees end of file immediately.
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
    /// bytes went to the terminal rather than to this crate.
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
    /// # Errors
    ///
    /// Returns [`Error::Spawn`] when the program cannot start, [`Error::Wait`] when its status
    /// cannot be collected, [`Error::TimedOut`] when the configured timeout expires, and
    /// [`Error::Terminated`] when a signal killed it.
    pub fn quiet(self) -> Result<Output, Error> {
        Pipeline::new(vec![self]).execute(Mode::Quiet)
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
    /// Returns the same errors as [`Command::parse`].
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

    pub(crate) fn resolve(&self, fallback: CommandDefaults) -> CommandDefaults {
        self.overrides.apply(self.overrides.base(fallback))
    }

    pub(crate) fn cleanup_temp(&mut self) -> io::Result<()> {
        self.owned_temp
            .as_mut()
            .map_or(Ok(()), OwnedTempFile::cleanup)
    }

    pub(crate) fn take_stdin(&mut self) -> Option<Stdio> {
        self.stdin.take()
    }

    pub(crate) fn has_explicit_stdout(&self) -> bool {
        self.stdout.is_some()
    }

    pub(crate) fn has_explicit_stderr(&self) -> bool {
        self.stderr.is_some()
    }

    pub(crate) fn take_stdout(&mut self) -> Option<Stdio> {
        self.stdout.take()
    }

    pub(crate) fn take_stderr(&mut self) -> Option<Stdio> {
        self.stderr.take()
    }

    pub(crate) fn into_invocation(self) -> (OsString, Vec<OsString>) {
        (self.program, self.arguments)
    }

    pub(crate) fn validate(&self) -> Result<(), Error> {
        fn has_nul(value: &OsStr) -> bool {
            value.as_encoded_bytes().contains(&0)
        }

        if let Some(failure) = &self.lookup_failure {
            return Err(Error::Lookup(match failure {
                crate::ResolveError::Missing => crate::ResolveError::Missing,
                crate::ResolveError::Denied => crate::ResolveError::Denied,
                crate::ResolveError::Io(error) => crate::ResolveError::Io(error.kind().into()),
            }));
        }
        if self.program.is_empty() {
            return Err(Error::EmptyCommand);
        }
        if has_nul(&self.program) {
            return Err(Error::InvalidInput { field: "program" });
        }
        if self.arguments.iter().any(|arg| has_nul(arg)) {
            return Err(Error::InvalidInput { field: "argument" });
        }
        if self
            .working_directory
            .as_deref()
            .is_some_and(|dir| has_nul(dir.as_os_str()))
        {
            return Err(Error::InvalidInput {
                field: "working directory",
            });
        }
        for (key, value) in &self.environment {
            if key.is_empty() || has_nul(key) || key.as_encoded_bytes().contains(&b'=') {
                return Err(Error::InvalidInput {
                    field: "environment key",
                });
            }
            if value.as_deref().is_some_and(has_nul) {
                return Err(Error::InvalidInput {
                    field: "environment value",
                });
            }
        }
        Ok(())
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

        let global = if self.inherit_exec_logger && has_global_loggers() {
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

struct OwnedTempFile {
    file: PathBuf,
    directory: PathBuf,
    file_removed: bool,
    armed: bool,
}

impl OwnedTempFile {
    fn cleanup(&mut self) -> io::Result<()> {
        fn ignore_missing(result: io::Result<()>) -> io::Result<()> {
            match result {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                result => result,
            }
        }

        if !self.armed {
            return Ok(());
        }
        if !self.directory.is_absolute() || self.file.parent() != Some(self.directory.as_path()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid temporary path",
            ));
        }
        if !self.file_removed {
            ignore_missing(fs::remove_file(&self.file))?;
            self.file_removed = true;
        }
        // Never recursively remove the directory, even if the child wrote other files.
        ignore_missing(fs::remove_dir(&self.directory))?;
        self.armed = false;
        Ok(())
    }

    fn persist(mut self) -> PathBuf {
        self.armed = false;
        std::mem::take(&mut self.file)
    }
}

impl Drop for OwnedTempFile {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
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
    fn global_hooks_can_be_suppressed_without_suppressing_local_hooks() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let global_count = Arc::new(AtomicUsize::new(0));
        let local_count = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&global_count);
        let handle = crate::add_logger(move |_| {
            count.fetch_add(1, Ordering::SeqCst);
        });
        let mut cmd = Command::new("fixture").inherit_exec_logger(false);
        let count = Arc::clone(&local_count);
        let _local = cmd.add_logger(move |_| {
            count.fetch_add(1, Ordering::SeqCst);
        });
        cmd.fire_hooks();
        assert_eq!(global_count.load(Ordering::SeqCst), 0);
        assert_eq!(local_count.load(Ordering::SeqCst), 1);
        handle.detach();
    }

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
