//! A single process: owned, chainable, modelled after [`std::process::Command`], and started without a shell.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as ProcessCommand, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::SystemTime;

use crate::error::Error;
use crate::log::{
    CommandView, Hook, LoggerHandle, LoggerList, add_instance_logger, global_hooks,
    has_global_loggers,
};
use crate::output::{Output, Stage};
use crate::pipeline::Pipeline;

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
    max_output_bytes: Option<usize>,
    loggers: Option<LoggerList>,
    logging_disabled: bool,
    temporary_file: Option<PathBuf>,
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
            max_output_bytes: None,
            loggers: None,
            logging_disabled: false,
            temporary_file: None,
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

    /// Limits the number of captured bytes retained per stream (`stdout` or `stderr`).
    ///
    /// Excess bytes continue to be drained and discarded so child processes cannot deadlock on full
    /// pipes.
    #[must_use]
    pub const fn max_output_bytes(mut self, limit: usize) -> Self {
        self.max_output_bytes = Some(limit);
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

    /// Executes the command as a child process, returning a handle to it.
    ///
    /// By default, stdin, stdout, and stderr are inherited from the parent unless configured with
    /// [`Command::stdin`], [`Command::stdout`], or [`Command::stderr`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Spawn`] when the program cannot start.
    pub fn spawn(mut self) -> Result<Child, Error> {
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
    /// cannot be collected.
    pub fn status(mut self) -> Result<ExitStatus, Error> {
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
    /// that reads it sees end of file immediately.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Spawn`] when the program cannot start, [`Error::Wait`] when its status
    /// cannot be collected, and [`Error::Terminated`] when a signal killed it.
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
    /// cannot be collected, and [`Error::Terminated`] when a signal killed it.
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
    /// cannot be collected, and [`Error::Terminated`] when a signal killed it.
    pub fn run(self) -> Result<Output, Error> {
        Pipeline::new(vec![self]).run()
    }

    /// Discards stdin, stdout and stderr, and still reports the exit code.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Spawn`] when the program cannot start, [`Error::Wait`] when its status
    /// cannot be collected, and [`Error::Terminated`] when a signal killed it.
    pub fn quiet(self) -> Result<Output, Error> {
        let started_at = SystemTime::now();
        self.fire_hooks();

        let mut command = self.process_command();
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let mut child = command.spawn().map_err(|source| Error::Spawn {
            program: self.program.clone(),
            source,
        })?;
        let status = child.wait().map_err(|source| Error::Wait {
            program: self.program.clone(),
            source,
        })?;
        let code = status.code().ok_or_else(|| Error::Terminated {
            program: self.program.clone(),
        })?;

        let stage = Stage {
            program: self.program.clone(),
            args: self.arguments.clone(),
            code,
            stdout: Vec::new(),
            stderr: Vec::new(),
        };

        Ok(Output {
            stdout: Vec::new(),
            stderr: Vec::new(),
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

    pub(crate) const fn output_limit(&self) -> Option<usize> {
        self.max_output_bytes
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

    pub(crate) fn arguments_slice(&self) -> &[OsString] {
        &self.arguments
    }

    pub(crate) fn process_command(&self) -> ProcessCommand {
        let mut command = ProcessCommand::new(&self.program);
        command.args(&self.arguments);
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
