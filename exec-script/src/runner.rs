//! Execution of parsed scripts. A stage owns its state; only I/O routes and budgets are shared.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use neotales_dotenv::QuoteStyle;
use neotales_env::{EnvError, ExpandOptions, LimitKind};
use neotales_exec::{Command, ResolveError};

use crate::Error;
use crate::ast::{
    Block, CommandExpr, CompareOp, Condition, ForExpr, ForSource, IfExpr, List, ListOp, Node,
    Pipeline, Redirect, Script, SwitchExpr, TestOp, TryExpr, WhileExpr, Word, WordPart,
};
use crate::builtins::{is_fallback_builtin, run_fallback};
use crate::path::{executable_test, glob_paths, resolve_command};
use crate::transport::{
    INTERMEDIATE_LIMIT, Input, Limits, Reservation, Routes, Sink, io_error, read_bounded,
};

/// File extension recognized by default.
pub const DEFAULT_EXTENSION: &str = ".vrun";
const KEY_NAME: &str = "vrun";
type Env = BTreeMap<String, String>;

/// The result of executing a portable script.
#[derive(Clone, Eq, PartialEq)]
#[non_exhaustive]
pub struct ScriptOutput {
    /// Exit status of the final statement, or `0` for an empty script.
    pub code: i32,
    /// Captured standard output; empty when inheriting standard streams.
    pub stdout: Vec<u8>,
    /// Captured standard error; empty when inheriting standard streams.
    pub stderr: Vec<u8>,
    /// Whether bytes from the final stdout capture were discarded due to the output limit.
    pub stdout_truncated: bool,
    /// Whether bytes from the final stderr capture were discarded due to the output limit.
    pub stderr_truncated: bool,
    /// Final script environment, without the read-only runtime variables.
    pub env: BTreeMap<String, String>,
}

impl fmt::Debug for ScriptOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScriptOutput")
            .field("code", &self.code)
            .field("stdout_bytes", &self.stdout.len())
            .field("stderr_bytes", &self.stderr.len())
            .field("stdout_truncated", &self.stdout_truncated)
            .field("stderr_truncated", &self.stderr_truncated)
            .field("env_count", &self.env.len())
            .finish_non_exhaustive()
    }
}

impl ScriptOutput {
    /// Whether the final stdout capture exceeded the configured byte limit.
    #[must_use]
    pub const fn stdout_truncated(&self) -> bool {
        self.stdout_truncated
    }

    /// Whether the final stderr capture exceeded the configured byte limit.
    #[must_use]
    pub const fn stderr_truncated(&self) -> bool {
        self.stderr_truncated
    }

    /// Whether the script finished with status `0`.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.code == 0
    }

    /// Standard output decoded lossily as UTF-8.
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// Standard error decoded lossily as UTF-8.
    #[must_use]
    pub fn error_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }

    /// Standard output split into lines; line endings are removed.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        split_lines(&self.stdout).collect()
    }

    /// Standard error split into lines; line endings are removed.
    #[must_use]
    pub fn error_lines(&self) -> Vec<String> {
        split_lines(&self.stderr).collect()
    }
}

/// Configures and executes portable `.vrun` scripts.
#[derive(Clone)]
pub struct Runner {
    env: Env,
    cwd: Option<PathBuf>,
    args: Vec<String>,
    extension: String,
    fail_fast: bool,
    inherit_exec_logger: bool,
    max_output_bytes: Option<usize>,
    max_loop_iterations: usize,
    timeout: Option<Duration>,
}

impl fmt::Debug for Runner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Runner")
            .field("has_cwd", &self.cwd.is_some())
            .field("arg_count", &self.args.len())
            .field("env_count", &self.env.len())
            .field("fail_fast", &self.fail_fast)
            .field("inherit_exec_logger", &self.inherit_exec_logger)
            .field("max_output_bytes", &self.max_output_bytes)
            .field("max_loop_iterations", &self.max_loop_iterations)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl Default for Runner {
    fn default() -> Self {
        Self::new()
    }
}

impl Runner {
    /// Seeds the runner with the Unicode entries in the current process environment.
    #[must_use]
    pub fn new() -> Self {
        let env = std::env::vars_os()
            .filter_map(|(key, val)| Some((key.into_string().ok()?, val.into_string().ok()?)))
            .filter(|(key, _)| runtime_variable(key).is_none())
            .fold(Env::new(), |mut env, (key, value)| {
                env_insert(&mut env, key, value);
                env
            });
        Self {
            env,
            cwd: None,
            args: Vec::new(),
            extension: DEFAULT_EXTENSION.to_owned(),
            fail_fast: false,
            inherit_exec_logger: false,
            max_output_bytes: None,
            max_loop_iterations: 100_000,
            timeout: Some(Duration::from_secs(300)),
        }
    }

    /// Sets the script working directory, relative to the host working directory if not absolute.
    #[must_use]
    pub fn current_dir(mut self, dir: impl AsRef<Path>) -> Self {
        self.cwd = Some(dir.as_ref().to_path_buf());
        self
    }

    /// Sets an initial variable. Read-only runtime names are ignored.
    #[must_use]
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        let _ = write_env(&mut self.env, key.into(), Some(value.into()));
        self
    }

    /// Sets several initial variables.
    #[must_use]
    pub fn envs<I, K, V>(mut self, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        for (key, value) in vars {
            let _ = write_env(&mut self.env, key.into(), Some(value.into()));
        }
        self
    }

    /// Removes a variable from the initial environment.
    #[must_use]
    pub fn env_remove(mut self, key: &str) -> Self {
        env_remove(&mut self.env, key);
        self
    }

    /// Clears the initial environment. Runtime variables remain available.
    #[must_use]
    pub fn env_clear(mut self) -> Self {
        self.env.clear();
        self
    }

    /// Appends a positional argument.
    #[must_use]
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Appends positional arguments without reparsing them.
    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Splits arguments using [`neotales_args::split`] before appending them.
    #[must_use]
    pub fn args_line(self, command_line: &str) -> Self {
        self.args(neotales_args::split(command_line))
    }

    /// Sets the extension used by the script-or-file convenience methods.
    #[must_use]
    pub fn extension(mut self, ext: impl Into<String>) -> Self {
        let ext = ext.into();
        self.extension = if ext.is_empty() || ext.starts_with('.') {
            ext
        } else {
            format!(".{ext}")
        };
        self
    }

    /// Sets the initial `set -e` state.
    #[must_use]
    pub const fn fail_fast(mut self, enabled: bool) -> Self {
        self.fail_fast = enabled;
        self
    }

    /// Lets child commands invoke process-wide `neotales_exec` loggers (off by default).
    ///
    /// These hooks receive raw expanded arguments, executable paths and working directories.
    /// Opt in only if the application's hooks can be trusted with those values.
    #[must_use]
    pub const fn inherit_exec_logger(mut self, enabled: bool) -> Self {
        self.inherit_exec_logger = enabled;
        self
    }

    /// Retains at most `limit` bytes per final capture stream. Does not limit pipes,
    /// redirected output, or substitution transport. See [`ScriptOutput::stdout_truncated`]
    /// and [`ScriptOutput::stderr_truncated`] for whether any bytes were discarded.
    #[must_use]
    pub const fn max_output_bytes(mut self, limit: usize) -> Self {
        self.max_output_bytes = Some(limit);
        self
    }

    /// Limits total loop body entries across the whole script; `0` permits no entries.
    #[must_use]
    pub const fn max_loop_iterations(mut self, limit: usize) -> Self {
        self.max_loop_iterations = limit;
        self
    }

    /// Sets the shared execution time budget (default: five minutes).
    #[must_use]
    pub const fn timeout(mut self, duration: Duration) -> Self {
        self.timeout = Some(duration);
        self
    }

    /// Disables the script-wide deadline, without removing other limits.
    #[must_use]
    pub const fn no_timeout(mut self) -> Self {
        self.timeout = None;
        self
    }

    /// Returns the script extension (default `.vrun`).
    #[must_use]
    pub fn get_extension(&self) -> &str {
        &self.extension
    }

    /// Whether `text` is a single line ending with the configured nonempty extension.
    #[must_use]
    pub fn is_script_file(&self, text: &str) -> bool {
        !self.extension.is_empty()
            && !text.contains(['\n', '\r'])
            && text.trim().ends_with(&self.extension)
    }

    /// Parses and runs inline source, inheriting the unredirected standard streams.
    ///
    /// Fallback utilities cannot read inherited stdin with a deadline in force. Redirect
    /// their input or use [`Self::no_timeout`] when blocking reads are acceptable.
    ///
    /// # Errors
    /// Returns parse or execution errors, including budget exhaustion.
    pub fn run(&self, source: &str) -> Result<ScriptOutput, Error> {
        let limits = self.limits();
        self.execute(&Script::parse(source)?, false, limits)
    }

    /// Parses and runs inline source, capturing unredirected output and using EOF for stdin.
    ///
    /// # Errors
    /// Returns parse or execution errors, including budget exhaustion.
    pub fn output(&self, source: &str) -> Result<ScriptOutput, Error> {
        let limits = self.limits();
        self.execute(&Script::parse(source)?, true, limits)
    }

    /// Runs an already parsed script, inheriting unredirected standard streams.
    ///
    /// # Errors
    /// Returns execution errors, including budget exhaustion.
    pub fn run_parsed(&self, script: &Script) -> Result<ScriptOutput, Error> {
        self.execute(script, false, self.limits())
    }

    /// Captures the unredirected output of an already parsed script, using EOF for stdin.
    ///
    /// # Errors
    /// Returns execution errors, including budget exhaustion.
    pub fn output_parsed(&self, script: &Script) -> Result<ScriptOutput, Error> {
        self.execute(script, true, self.limits())
    }

    /// Reads source relative to the host working directory and runs it with inherited stdio.
    ///
    /// # Errors
    /// Returns file, parse or execution errors.
    pub fn run_file(&self, path: impl AsRef<Path>) -> Result<ScriptOutput, Error> {
        self.execute_file(path.as_ref(), false)
    }

    /// Reads source relative to the host working directory and captures the script's output.
    ///
    /// # Errors
    /// Returns file, parse or execution errors.
    pub fn output_file(&self, path: impl AsRef<Path>) -> Result<ScriptOutput, Error> {
        self.execute_file(path.as_ref(), true)
    }

    /// Runs `text` as either source or a file, inheriting standard streams.
    ///
    /// # Errors
    /// Returns file, parse or execution errors.
    pub fn run_script(&self, text: &str) -> Result<ScriptOutput, Error> {
        if self.is_script_file(text) {
            self.run_file(text.trim())
        } else {
            self.run(text)
        }
    }

    /// Runs `text` as either source or a file, capturing standard output and error.
    ///
    /// # Errors
    /// Returns file, parse or execution errors.
    pub fn output_script(&self, text: &str) -> Result<ScriptOutput, Error> {
        if self.is_script_file(text) {
            self.output_file(text.trim())
        } else {
            self.output(text)
        }
    }

    fn limits(&self) -> Arc<Limits> {
        Arc::new(Limits::new(self.timeout, self.max_loop_iterations))
    }

    fn execute_file(&self, path: &Path, capture: bool) -> Result<ScriptOutput, Error> {
        let limits = self.limits();
        let source = read_text(path, crate::lexer::MAX_SOURCE_BYTES, &limits)?;
        self.execute(&Script::parse(&source)?, capture, limits)
    }

    fn execute(
        &self,
        script: &Script,
        capture: bool,
        limits: Arc<Limits>,
    ) -> Result<ScriptOutput, Error> {
        limits.check()?;
        let process_cwd = std::env::current_dir().map_err(io_error)?;
        let cwd = self
            .cwd
            .as_ref()
            .map_or_else(|| process_cwd.clone(), |cwd| process_cwd.join(cwd))
            .canonicalize()
            .map_err(io_error)?;
        if !cwd.is_dir() {
            return Err(builtin_error("cwd", "working directory is not a directory"));
        }
        let env_bytes = self.env.iter().fold(0usize, |size, (key, value)| {
            size.saturating_add(entry_bytes(key, value))
        });
        let env_bytes = limits.reserve_environment(env_bytes)?;
        let (input, out, err) = if capture {
            (
                Input::Null,
                Sink::capture(self.max_output_bytes, false),
                Sink::capture(self.max_output_bytes, false),
            )
        } else {
            (Input::Inherit, Sink::Stdout, Sink::Stderr)
        };
        let mut state = State {
            env: RefCell::new(Arc::new(LiveEnv {
                entries: self.env.clone(),
                bytes: env_bytes,
            })),
            cwd,
            dir_stack: Vec::new(),
            old_cwd: None,
            args: &self.args,
            routes: Routes { input, out, err },
            limits,
            fail_fast: self.fail_fast,
            inherit_exec_logger: self.inherit_exec_logger,
            policy: StopPolicy::Normal,
            flow: Flow::None,
            last_subst: Cell::new(None),
        };
        state.set_env("PWD".into(), Some(state.cwd.to_string_lossy().into_owned()))?;
        state.set_code(0)?;
        let code = state.run_block(script.block())?;
        let stdout = state.routes.out.take()?;
        let stderr = state.routes.err.take()?;
        let env = state.env.into_inner();
        let env = match Arc::try_unwrap(env) {
            Ok(env) => env.entries,
            Err(env) => env.entries.clone(),
        };
        Ok(ScriptOutput {
            code,
            stdout: stdout.bytes,
            stderr: stderr.bytes,
            stdout_truncated: stdout.truncated,
            stderr_truncated: stderr.truncated,
            env,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StopPolicy {
    Normal,
    Trap,
    Ignore,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Flow {
    None,
    Exit,
    Break,
    Continue,
}

struct State<'a> {
    env: RefCell<Arc<LiveEnv>>,
    cwd: PathBuf,
    dir_stack: Vec<PathBuf>,
    old_cwd: Option<PathBuf>,
    args: &'a [String],
    routes: Routes,
    limits: Arc<Limits>,
    fail_fast: bool,
    inherit_exec_logger: bool,
    policy: StopPolicy,
    flow: Flow,
    last_subst: Cell<Option<i32>>,
}

struct LiveEnv {
    entries: Env,
    bytes: Reservation,
}

impl Deref for LiveEnv {
    type Target = Env;

    fn deref(&self) -> &Env {
        &self.entries
    }
}

impl LiveEnv {
    fn write(
        env: &mut Arc<Self>,
        limits: &Limits,
        key: String,
        value: Option<String>,
    ) -> Result<(), Error> {
        let old = env_get(env, &key).map(String::as_str);
        if old == value.as_deref() && (old.is_none() || env.contains_key(&key)) {
            return Ok(());
        }
        let previous = old.map_or(0, |value| entry_bytes(&key, value));
        let next = value.as_deref().map_or(0, |value| entry_bytes(&key, value));
        let new_size = (env.bytes.count() - previous).saturating_add(next);

        if let Some(env) = Arc::get_mut(env) {
            let old_size = env.bytes.count();
            if new_size > old_size && !env.bytes.resize(new_size) {
                return Err(Error::EnvironmentLimit);
            }
            replace_binding(&mut env.entries, key, value);
            if new_size < old_size {
                env.bytes.resize(new_size);
            }
        } else {
            // Reserve before cloning. Drop the replaced value from the clone by not
            // copying it in the first place; the old snapshot stays charged separately.
            let bytes = limits.reserve_environment(new_size)?;
            let mut entries: Env = env
                .iter()
                .filter(|(name, _)| !names_equal(name, &key))
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect();
            if let Some(value) = value {
                entries.insert(key, value);
            }
            *env = Arc::new(Self { entries, bytes });
        }
        Ok(())
    }
}

struct SavedBinding {
    value: String,
    _bytes: Reservation,
}

impl State<'_> {
    fn fork(&self, routes: Routes) -> Self {
        Self {
            env: self.env.clone(),
            cwd: self.cwd.clone(),
            dir_stack: self.dir_stack.clone(),
            old_cwd: self.old_cwd.clone(),
            args: self.args,
            routes,
            limits: Arc::clone(&self.limits),
            fail_fast: self.fail_fast,
            inherit_exec_logger: self.inherit_exec_logger,
            policy: self.policy,
            flow: Flow::None,
            last_subst: Cell::new(None),
        }
    }

    fn set_code(&self, code: i32) -> Result<(), Error> {
        self.set_env("EXIT_CODE".into(), Some(code.to_string()))
    }

    fn set_env(&self, key: String, val: Option<String>) -> Result<(), Error> {
        validate_key(&key)?;
        validate_value(val.as_deref())?;
        LiveEnv::write(&mut self.env.borrow_mut(), &self.limits, key, val)
    }

    fn save_binding(&self, key: &str) -> Result<Option<SavedBinding>, Error> {
        env_get(&self.env.borrow(), key)
            .map(|value| {
                Ok(SavedBinding {
                    _bytes: self.limits.reserve_environment(entry_bytes(key, value))?,
                    value: value.clone(),
                })
            })
            .transpose()
    }

    fn restore_binding<T>(
        &self,
        key: String,
        saved: Option<SavedBinding>,
        result: Result<T, Error>,
    ) -> Result<T, Error> {
        let value = saved.map(|saved| saved.value);
        let restored = self.set_env(key, value);
        match result {
            Err(err) => Err(err),
            Ok(value) => restored.map(|()| value),
        }
    }

    fn stops_on(&self, code: i32) -> bool {
        code != 0
            && match self.policy {
                StopPolicy::Normal => self.fail_fast,
                StopPolicy::Trap => true,
                StopPolicy::Ignore => false,
            }
    }

    fn run_block(&mut self, script: &Block) -> Result<i32, Error> {
        let mut code = 0;
        for list in script.statements() {
            self.limits.check()?;
            code = self.run_list(list)?;
            if self.flow != Flow::None || self.stops_on(code) {
                break;
            }
        }
        self.limits.check()?;
        Ok(code)
    }

    fn run_list(&mut self, list: &List) -> Result<i32, Error> {
        let mut code = self.run_pipeline(&list.first)?;
        self.set_code(code)?;
        for (op, pipeline) in &list.rest {
            if self.flow != Flow::None {
                break;
            }
            if (code == 0) == (*op == ListOp::And) {
                code = self.run_pipeline(pipeline)?;
                self.set_code(code)?;
            }
        }
        Ok(code)
    }

    fn run_pipeline(&mut self, pipeline: &Pipeline) -> Result<i32, Error> {
        self.limits.check()?;
        let code = match pipeline.stages.as_slice() {
            [] => 0,
            [node] => self.run_node(node)?,
            stages => self.run_stages(stages)?,
        };
        Ok(if pipeline.negated && self.flow == Flow::None {
            i32::from(code == 0)
        } else {
            code
        })
    }

    fn run_stages(&self, stages: &[Node]) -> Result<i32, Error> {
        let _workers = self.limits.reserve_workers(stages.len())?;
        thread::scope(|scope| {
            let mut jobs = Vec::with_capacity(stages.len());
            let mut input = self.routes.input.clone();
            for (index, node) in stages.iter().enumerate() {
                let final_stage = index + 1 == stages.len();
                let (out, next_input) = if final_stage {
                    (self.routes.out.clone(), Input::Null)
                } else {
                    let (reader, writer) = io::pipe().map_err(io_error)?;
                    (Sink::Pipe(Arc::new(writer)), Input::Pipe(Arc::new(reader)))
                };
                let mut stage = self.fork(Routes {
                    input,
                    out,
                    err: self.routes.err.clone(),
                });
                input = next_input;
                jobs.push(
                    thread::Builder::new()
                        .spawn_scoped(scope, move || {
                            let result = stage.run_node(node);
                            if !final_stage && result.as_ref().is_err_and(pipe_closed) {
                                Ok(1)
                            } else {
                                result
                            }
                        })
                        .map_err(io_error)?,
                );
            }
            drop(input);
            let mut last = Ok(0);
            for job in jobs {
                let result = job
                    .join()
                    .unwrap_or_else(|_| Err(io_error(io::Error::other("pipeline stage failed"))));
                last = prefer_failure(last, result);
            }
            last
        })
    }

    fn run_node(&mut self, node: &Node) -> Result<i32, Error> {
        self.limits.check()?;
        match node {
            Node::Command(expr) => self.run_command(expr),
            Node::Group { script, redirects } => {
                let routes = self.open_routes(redirects)?;
                self.fork(routes).run_block(script)
            }
            Node::If(expr) => self.with_routes(&expr.redirects, |state| state.run_if(expr)),
            Node::Try(expr) => self.with_routes(&expr.redirects, |state| state.run_try(expr)),
            Node::Switch(expr) => self.with_routes(&expr.redirects, |state| state.run_switch(expr)),
            Node::For(expr) => self.with_routes(&expr.redirects, |state| state.run_for(expr)),
            Node::While(expr) => self.with_routes(&expr.redirects, |state| state.run_while(expr)),
            Node::Break => {
                self.flow = Flow::Break;
                Ok(0)
            }
            Node::Continue => {
                self.flow = Flow::Continue;
                Ok(0)
            }
        }
    }

    fn with_routes<T>(
        &mut self,
        redirects: &[Redirect],
        run: impl FnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        if redirects.is_empty() {
            return run(self);
        }
        let routes = self.open_routes(redirects)?;
        let saved = std::mem::replace(&mut self.routes, routes);
        let result = run(self);
        self.routes = saved;
        result
    }

    fn run_if(&mut self, expr: &IfExpr) -> Result<i32, Error> {
        for branch in &expr.branches {
            let (matched, code) = self.predicate(&branch.condition)?;
            if self.flow != Flow::None {
                return Ok(code);
            }
            if matched {
                return self.run_block(&branch.body);
            }
        }
        expr.else_branch
            .as_ref()
            .map_or(Ok(0), |body| self.run_block(body))
    }

    fn run_try(&mut self, expr: &TryExpr) -> Result<i32, Error> {
        let saved = std::mem::replace(&mut self.policy, StopPolicy::Trap);
        let result = self.run_block(&expr.body);
        self.policy = saved;
        let code = result?;
        if code == 0 || self.flow != Flow::None {
            return Ok(code);
        }
        expr.catches
            .iter()
            .find(|arm| arm.codes.is_empty() || arm.codes.contains(&code))
            .map_or(Ok(code), |arm| self.run_block(&arm.body))
    }

    fn run_switch(&mut self, expr: &SwitchExpr) -> Result<i32, Error> {
        let subject = self.expand_word(&expr.subject, &self.routes)?;
        let mut first = None;
        'arms: for (index, arm) in expr.arms.iter().enumerate() {
            if arm.is_default {
                first = Some(index);
            }
            for label in &arm.labels {
                if self.expand_word(label, &self.routes)? == subject {
                    first = Some(index);
                    break 'arms;
                }
            }
        }
        let Some(first) = first else { return Ok(0) };
        let mut code = 0;
        for arm in &expr.arms[first..] {
            code = self.run_block(&arm.body)?;
            if self.flow == Flow::Break {
                self.flow = Flow::None;
                break;
            }
            if self.flow != Flow::None || !arm.fallthrough || self.stops_on(code) {
                break;
            }
        }
        Ok(code)
    }

    fn run_for(&mut self, expr: &ForExpr) -> Result<i32, Error> {
        validate_key(&expr.name)?;
        let old = self.save_binding(&expr.name)?;
        let result = self.run_for_source(expr);
        self.restore_binding(expr.name.clone(), old, result)
    }

    fn run_for_source(&mut self, expr: &ForExpr) -> Result<i32, Error> {
        match &expr.source {
            ForSource::Words(words) => {
                let items = self.expand_words(words, &self.routes)?;
                self.for_items(expr, items)
            }
            ForSource::Range {
                start,
                end,
                inclusive,
            } => {
                if *inclusive {
                    self.for_items(expr, (*start..=*end).map(|i| i.to_string()))
                } else {
                    self.for_items(expr, (*start..*end).map(|i| i.to_string()))
                }
            }
            ForSource::LinesCommand(script) => {
                let (code, bytes) = self.substitute(script, &self.routes)?;
                if code != 0 {
                    return Ok(code);
                }
                self.for_items(expr, split_lines(&bytes))
            }
            ForSource::LinesFile(word) => {
                let input = self.open_input(word, &self.routes)?;
                let bytes = read_bounded(
                    input.reader(&self.limits)?,
                    INTERMEDIATE_LIMIT,
                    &self.limits,
                )?;
                self.for_items(expr, split_lines(&bytes))
            }
            ForSource::Glob(word) => {
                let pattern = self.expand_word(word, &self.routes)?;
                let paths = glob_paths(&self.cwd, &pattern, &self.limits)?;
                self.for_items(expr, paths)
            }
        }
    }

    fn for_items(
        &mut self,
        expr: &ForExpr,
        items: impl IntoIterator<Item = String>,
    ) -> Result<i32, Error> {
        let mut code = 0;
        for value in items {
            self.limits.enter_loop()?;
            self.set_env(expr.name.clone(), Some(value))?;
            code = self.run_block(&expr.body)?;
            if !self.loop_next(code) {
                break;
            }
        }
        Ok(code)
    }

    fn run_while(&mut self, expr: &WhileExpr) -> Result<i32, Error> {
        let mut last = 0;
        loop {
            let (matched, code) = self.predicate(&expr.condition)?;
            if self.flow != Flow::None {
                return Ok(code);
            }
            if !matched {
                return Ok(last);
            }
            self.limits.enter_loop()?;
            last = self.run_block(&expr.body)?;
            if !self.loop_next(last) {
                return Ok(last);
            }
        }
    }

    fn loop_next(&mut self, code: i32) -> bool {
        match self.flow {
            Flow::None => !self.stops_on(code),
            Flow::Exit => false,
            Flow::Break | Flow::Continue => {
                let again = self.flow == Flow::Continue;
                self.flow = Flow::None;
                again
            }
        }
    }

    fn predicate(&mut self, condition: &Condition) -> Result<(bool, i32), Error> {
        let before = std::mem::replace(&mut self.policy, StopPolicy::Ignore);
        let result = self.eval_condition(condition);
        self.policy = before;
        result
    }

    fn eval_condition(&mut self, expr: &Condition) -> Result<(bool, i32), Error> {
        self.limits.check()?;
        let yes = match expr {
            Condition::Bool(value) => *value,
            Condition::Not(inner) => {
                let result = self.eval_condition(inner)?;
                if self.flow != Flow::None {
                    return Ok(result);
                }
                !result.0
            }
            Condition::And(left, right) => {
                let left = self.eval_condition(left)?;
                if self.flow != Flow::None || !left.0 {
                    return Ok(left);
                }
                return self.eval_condition(right);
            }
            Condition::Or(left, right) => {
                let left = self.eval_condition(left)?;
                if self.flow != Flow::None || left.0 {
                    return Ok(left);
                }
                return self.eval_condition(right);
            }
            Condition::Test { op, operand } => {
                let value = self.expand_word(operand, &self.routes)?;
                match op {
                    TestOp::Empty => value.is_empty(),
                    TestOp::NonEmpty => !value.is_empty(),
                    other => self.file_test(*other, &self.path(&value)),
                }
            }
            Condition::Compare { left, op, right } => {
                let left = self.expand_word(left, &self.routes)?;
                let right = self.expand_word(right, &self.routes)?;
                compare_values(&left, *op, &right)
            }
            Condition::Command(pipeline) => {
                let code = self.run_pipeline(pipeline)?;
                self.set_code(code)?;
                return Ok((code == 0, code));
            }
        };
        Ok((yes, i32::from(!yes)))
    }

    fn file_test(&self, op: TestOp, path: &Path) -> bool {
        match op {
            TestOp::Exists => path.exists(),
            TestOp::File => path.is_file(),
            TestOp::Dir => path.is_dir(),
            TestOp::NonEmptyFile => path.metadata().is_ok_and(|m| m.is_file() && m.len() != 0),
            TestOp::Symlink => path
                .symlink_metadata()
                .is_ok_and(|m| m.file_type().is_symlink()),
            TestOp::Executable => executable_test(path, &self.env.borrow()),
            TestOp::Empty | TestOp::NonEmpty => unreachable!("string test"),
        }
    }

    fn path(&self, raw: &str) -> PathBuf {
        self.cwd.join(raw)
    }

    fn open_input(&self, word: &Word, routes: &Routes) -> Result<Input, Error> {
        let raw = self.expand_word(word, routes)?;
        if raw == "/dev/null" {
            Ok(Input::Null)
        } else {
            let file = File::open(self.path(&raw)).map_err(io_error)?;
            Ok(Input::File(Arc::new(file)))
        }
    }

    fn open_sink(&self, word: &Word, append: bool, routes: &Routes) -> Result<Sink, Error> {
        let raw = self.expand_word(word, routes)?;
        if raw == "/dev/null" {
            Ok(Sink::Null)
        } else {
            let file = OpenOptions::new()
                .create(true)
                .write(true)
                .append(append)
                .truncate(!append)
                .open(self.path(&raw))
                .map_err(io_error)?;
            Ok(Sink::File(Arc::new(file)))
        }
    }

    fn open_routes(&self, redirects: &[Redirect]) -> Result<Routes, Error> {
        let mut routes = self.routes.clone();
        for redirect in redirects {
            self.limits.check()?;
            match redirect {
                Redirect::StdoutCreate(word) | Redirect::StdoutAppend(word) => {
                    routes.out = self.open_sink(
                        word,
                        matches!(redirect, Redirect::StdoutAppend(_)),
                        &routes,
                    )?;
                }
                Redirect::StderrCreate(word) | Redirect::StderrAppend(word) => {
                    routes.err = self.open_sink(
                        word,
                        matches!(redirect, Redirect::StderrAppend(_)),
                        &routes,
                    )?;
                }
                Redirect::BothCreate(word) | Redirect::BothAppend(word) => {
                    let sink =
                        self.open_sink(word, matches!(redirect, Redirect::BothAppend(_)), &routes)?;
                    routes.out = sink.clone();
                    routes.err = sink;
                }
                Redirect::StderrToStdout => routes.err = routes.out.clone(),
                Redirect::StdinFile(word) => routes.input = self.open_input(word, &routes)?,
                Redirect::StdinCommand(script) => {
                    routes.input = Input::bytes(self.substitute(script, &routes)?.1)?;
                }
                Redirect::HereString(word) | Redirect::HereDoc(word) => {
                    let mut bytes = self.expand_word(word, &routes)?.into_bytes();
                    if matches!(redirect, Redirect::HereString(_)) {
                        bytes.push(b'\n');
                    }
                    routes.input = Input::bytes(bytes)?;
                }
            }
        }
        Ok(routes)
    }

    fn run_command(&mut self, expr: &CommandExpr) -> Result<i32, Error> {
        self.last_subst.set(None);
        let routes = self.open_routes(&expr.redirects)?;
        let prefix = expr
            .words
            .iter()
            .take_while(|word| word.is_assignment())
            .count();
        let mut restore = Vec::new();
        let local = prefix < expr.words.len();
        let result = (|| {
            for word in &expr.words[..prefix] {
                let (key, value) = self.assignment(word, &routes)?;
                if local {
                    restore.push((key.clone(), self.save_binding(&key)?));
                }
                self.set_env(key, value)?;
            }
            let rest = &expr.words[prefix..];
            if rest.is_empty() {
                return Ok(self.last_subst.take().unwrap_or(0));
            }
            if matches!(rest[0].parts.as_slice(), [WordPart::Expandable(name)] if name == "export")
                && rest[0].unquoted
            {
                return self.export(&rest[1..], &routes);
            }
            let mut words = self.expand_words(rest, &routes)?.into_iter();
            let Some(program) = words.next() else {
                return Ok(0);
            };
            let args = words.as_slice();
            if program == "export" {
                for arg in args {
                    let (key, value) = arg
                        .split_once('=')
                        .map_or((arg.as_str(), None), |(key, val)| {
                            (key, Some(val.to_owned()))
                        });
                    validate_key(key)?;
                    if value.is_some() {
                        self.set_env(key.to_owned(), value)?;
                    }
                }
                return Ok(self.last_subst.take().unwrap_or(0));
            }
            if let Some(code) = self.run_builtin(&program, args, &routes)? {
                return Ok(code);
            }
            let resolved = resolve_command(&program, &self.env.borrow(), &self.cwd);
            match resolved {
                Ok(path) => self.run_external(path, words, &routes),
                Err(ResolveError::Missing) if is_fallback_builtin(&program) => run_fallback(
                    &program,
                    args,
                    &self.cwd,
                    &self.env.borrow(),
                    &routes,
                    &self.limits,
                ),
                Err(ResolveError::Missing) => start_failure(127, &routes),
                Err(ResolveError::Denied) => start_failure(126, &routes),
                Err(err) => Err(neotales_exec::Error::Lookup(err).into()),
            }
        })();
        restore
            .into_iter()
            .rev()
            .fold(result, |result, (key, saved)| {
                self.restore_binding(key, saved, result)
            })
    }

    fn run_external(
        &self,
        path: PathBuf,
        args: impl Iterator<Item = String>,
        routes: &Routes,
    ) -> Result<i32, Error> {
        let _child_env = self
            .limits
            .reserve_environment(self.env.borrow().bytes.count())?;
        let (stdin, writer) = routes.input.stdio(&self.limits)?;
        let mut command = Command::new_owned(path.into_os_string())
            .ignore_defaults()
            .inherit_exec_logger(self.inherit_exec_logger)
            .env_clear()
            .envs(self.env.borrow().iter())
            .current_dir(&self.cwd)
            .args_owned(args.map(Into::into))
            .stdin(stdin);
        let out_policy = routes.out.capture_policy();
        let err_policy = routes.err.capture_policy();
        // The core supervisor has one capture policy per process. When the two
        // descriptors are duplicated or have different policies, use a separate
        // drainer for the exceptional sink to retain descriptor order and limits.
        let merged = routes.out.same_capture(&routes.err);
        let mut drain = None;
        if merged {
            let (pipe, worker) = routes.out.capture_pipe(&self.limits)?;
            command = command
                .stdout(pipe.try_clone().map_err(io_error)?)
                .stderr(pipe);
            drain = Some(worker);
        } else {
            command = command.stdout(stdout_stdio(&routes.out)?);
            if matches!(routes.err, Sink::Stdout) {
                command = command.stderr(routes.err.stdio()?);
            } else if out_policy.is_some() && err_policy.is_some() && out_policy != err_policy {
                let (pipe, worker) = routes.err.capture_pipe(&self.limits)?;
                command = command.stderr(pipe);
                drain = Some(worker);
            } else {
                command = command.stderr(routes.err.stdio()?);
            }
            if let Some((Some(cap), hard)) = out_policy.or(err_policy) {
                command = command.max_output_bytes(cap).fail_on_output_limit(hard);
            }
        }
        if let Some(timeout) = self.limits.remaining()? {
            command = command.timeout(timeout);
        }
        let output = command.output().map_err(Error::from);
        let written = writer.map_or(Ok(()), |worker| worker.finish(true));
        let drained = drain.map_or(Ok(()), |worker| worker.finish(output.is_err()));
        // A drain reaching the deadline (or hitting its own byte cap) must not hide
        // an incomplete OS process cleanup.
        let output = if output.as_ref().is_err_and(cleanup_incomplete) {
            output
        } else {
            drained.and(written)?;
            output
        };
        match output {
            Ok(output) => {
                routes
                    .out
                    .write_captured(&output.stdout, output.stdout_truncated)?;
                routes
                    .err
                    .write_captured(&output.stderr, output.stderr_truncated)?;
                Ok(output.code)
            }
            Err(Error::Exec(neotales_exec::Error::TimedOut { .. })) => Err(Error::Timeout),
            Err(Error::Exec(neotales_exec::Error::OutputTooLarge { .. })) => {
                Err(Error::IntermediateLimit)
            }
            Err(Error::Exec(neotales_exec::Error::Terminated { status, .. }))
                if matches!(routes.out, Sink::Pipe(_)) =>
            {
                #[cfg(unix)]
                let code = {
                    use std::os::unix::process::ExitStatusExt as _;
                    status.signal().map_or(1, |signal| 128 + signal)
                };
                #[cfg(not(unix))]
                let code = status.code().unwrap_or(1);
                Ok(code)
            }
            Err(Error::Exec(neotales_exec::Error::Spawn { ref source, .. }))
                if could_not_start(source).is_some() =>
            {
                start_failure(could_not_start(source).unwrap_or(126), routes)
            }
            Err(err) => Err(err),
        }
    }

    fn run_builtin(
        &mut self,
        name: &str,
        args: &[String],
        routes: &Routes,
    ) -> Result<Option<i32>, Error> {
        let code = match name {
            "true" => 0,
            "false" => 1,
            "exit" | "return" => {
                let code = match args {
                    [] if name == "exit" => env_get(&self.env.borrow(), "EXIT_CODE")
                        .and_then(|status| status.parse().ok())
                        .unwrap_or(0),
                    [] => 0,
                    [code] => code
                        .trim()
                        .parse()
                        .map_err(|_| builtin_error(name, "invalid exit code"))?,
                    _ => return Err(builtin_error(name, "expected at most one exit code")),
                };
                self.flow = Flow::Exit;
                code
            }
            "set" => match args {
                [flag] if flag == "-e" || flag == "+e" => {
                    self.fail_fast = flag == "-e";
                    0
                }
                _ => 1,
            },
            "shift" => {
                let count = match args {
                    [] => Some(1),
                    [count] if count.bytes().all(|byte| byte.is_ascii_digit()) => {
                        count.parse().ok()
                    }
                    _ => None,
                };
                let Some(rest) = count.and_then(|count| self.args.get(count..)) else {
                    return Ok(Some(1));
                };
                self.args = rest;
                0
            }
            "unset" => {
                for key in args {
                    validate_key(key)?;
                }
                for key in args {
                    self.set_env(key.clone(), None)?;
                }
                0
            }
            "dotenv" => self.dotenv(args, routes)?,
            "pwd" | "cwd" if args.is_empty() => {
                routes
                    .out
                    .write(format!("{}\n", self.cwd.display()).as_bytes())?;
                0
            }
            "pwd" | "cwd" => return Err(builtin_error(name, "expected no operands")),
            "cd" | "pushd" | "popd" => {
                self.change_directory(name, args, routes)?;
                0
            }
            _ => return Ok(None),
        };
        Ok(Some(code))
    }

    fn change_directory(
        &mut self,
        name: &str,
        args: &[String],
        routes: &Routes,
    ) -> Result<(), Error> {
        let use_previous = name == "cd" && matches!(args, [dir] if dir == "-");
        let requested = match (name, args) {
            ("cd", []) => {
                let env = self.env.borrow();
                let home = env_get(&env, "HOME").or_else(|| {
                    if cfg!(windows) {
                        env_get(&env, "USERPROFILE")
                    } else {
                        None
                    }
                });
                self.path(
                    home.filter(|dir| !dir.is_empty())
                        .ok_or_else(|| builtin_error(name, "home directory not set"))?,
                )
            }
            ("cd", [_]) if use_previous => self
                .old_cwd
                .clone()
                .or_else(|| {
                    env_get(&self.env.borrow(), "OLDPWD")
                        .filter(|dir| !dir.is_empty())
                        .map(|dir| self.path(dir))
                })
                .ok_or_else(|| builtin_error(name, "previous directory not set"))?,
            ("cd" | "pushd", [dir]) => self.path(dir),
            ("pushd" | "popd", []) => self
                .dir_stack
                .last()
                .cloned()
                .ok_or_else(|| builtin_error(name, "directory stack is empty"))?,
            _ => return Err(builtin_error(name, "unexpected directory operands")),
        };
        let next = requested.canonicalize().map_err(io_error)?;
        if !next.is_dir() {
            return Err(builtin_error(name, "not a directory"));
        }
        if matches!(name, "pushd" | "popd") && args.is_empty() {
            self.dir_stack.pop();
        }
        if name == "pushd" {
            self.dir_stack.push(self.cwd.clone());
        }
        let previous = std::mem::replace(&mut self.cwd, next);
        self.set_env(
            "OLDPWD".into(),
            Some(previous.to_string_lossy().into_owned()),
        )?;
        self.set_env("PWD".into(), Some(self.cwd.to_string_lossy().into_owned()))?;
        self.old_cwd = Some(previous);
        if name != "cd" || use_previous {
            let mut text = self.cwd.to_string_lossy().into_owned();
            if name != "cd" {
                for dir in self.dir_stack.iter().rev() {
                    text.push(' ');
                    text.push_str(&dir.to_string_lossy());
                }
            }
            text.push('\n');
            routes.out.write(text.as_bytes())?;
        }
        Ok(())
    }

    fn export(&self, words: &[Word], routes: &Routes) -> Result<i32, Error> {
        for word in words {
            if matches!(word.parts.as_slice(), [WordPart::AllArgs]) {
                for arg in self.args {
                    if let Some((key, val)) = arg.split_once('=') {
                        self.set_env(key.to_owned(), Some(val.to_owned()))?;
                    } else {
                        validate_key(arg)?;
                    }
                }
                continue;
            }
            let (key, val) = self.assignment(word, routes)?;
            if val.is_some() {
                self.set_env(key, val)?;
            }
        }
        Ok(self.last_subst.take().unwrap_or(0))
    }

    fn dotenv(&self, args: &[String], routes: &Routes) -> Result<i32, Error> {
        if args.is_empty() {
            return Err(builtin_error("dotenv", "expected at least one file"));
        }
        for arg in args {
            let contents = read_text(&self.path(arg), INTERMEDIATE_LIMIT, &self.limits)?;
            let document = neotales_dotenv::parse(&contents);
            if document.first_invalid().is_some() {
                return Err(builtin_error("dotenv", "invalid dotenv document"));
            }
            for entry in document.assignments() {
                self.limits.check()?;
                validate_key(entry.key())?;
                let value = match entry.quote() {
                    QuoteStyle::Single | QuoteStyle::Raw => entry.value().to_owned(),
                    QuoteStyle::Unquoted | QuoteStyle::Double => {
                        self.expand_text(entry.value(), routes)?.into_owned()
                    }
                    _ => return Err(builtin_error("dotenv", "unsupported quote style")),
                };
                self.set_env(entry.key().to_owned(), Some(value))?;
            }
        }
        Ok(0)
    }

    fn assignment(&self, word: &Word, routes: &Routes) -> Result<(String, Option<String>), Error> {
        for (index, part) in word.parts.iter().enumerate() {
            let (WordPart::Literal(raw) | WordPart::Expandable(raw)) = part else {
                continue;
            };
            if let Some((key, value)) = raw.split_once('=') {
                let mut name = self.expand_parts(&word.parts[..index], routes)?;
                let mut value_text = String::new();
                if matches!(part, WordPart::Expandable(_)) {
                    name.push_str(&self.expand_text(key, routes)?);
                    validate_key(&name)?;
                    value_text.push_str(&self.expand_text(value, routes)?);
                } else {
                    name.push_str(key);
                    validate_key(&name)?;
                    value_text.push_str(value);
                }
                append_text(
                    &mut value_text,
                    &self.expand_parts(&word.parts[index + 1..], routes)?,
                )?;
                return Ok((name, Some(value_text)));
            }
        }
        let name = self.expand_word(word, routes)?;
        validate_key(&name)?;
        Ok((name, None))
    }

    fn expand_words(&self, words: &[Word], routes: &Routes) -> Result<Vec<String>, Error> {
        let mut bytes = 0usize;
        let mut expanded = Vec::with_capacity(words.len());
        for word in words {
            self.limits.check()?;
            if matches!(word.parts.as_slice(), [WordPart::AllArgs]) {
                for arg in self.args {
                    bytes = charge_word(bytes, arg)?;
                    expanded.push(arg.clone());
                }
            } else {
                let value = self.expand_word(word, routes)?;
                bytes = charge_word(bytes, &value)?;
                expanded.push(value);
            }
        }
        Ok(expanded)
    }

    fn expand_word(&self, word: &Word, routes: &Routes) -> Result<String, Error> {
        self.expand_parts(&word.parts, routes)
    }

    fn expand_parts(&self, parts: &[WordPart], routes: &Routes) -> Result<String, Error> {
        let mut result = String::new();
        for part in parts {
            self.limits.check()?;
            match part {
                WordPart::Literal(raw) => append_text(&mut result, raw)?,
                WordPart::Expandable(raw) => {
                    append_text(&mut result, &self.expand_text(raw, routes)?)?;
                }
                WordPart::CommandSubst(script) => {
                    let (code, bytes) = self.substitute(script, routes)?;
                    self.last_subst.set(Some(code));
                    let text = String::from_utf8_lossy(&bytes);
                    let mut stripped = text.as_ref();
                    while let Some(line) = stripped.strip_suffix('\n') {
                        stripped = line.strip_suffix('\r').unwrap_or(line);
                    }
                    append_text(&mut result, stripped)?;
                }
                WordPart::Arithmetic(expr) => {
                    let count = self.args.len().to_string();
                    let env = self.env.borrow();
                    let value = expr.evaluate(|name| {
                        if name == "#" {
                            Some(&count)
                        } else if let Ok(index) = name.parse::<usize>() {
                            if index == 0 {
                                Some(KEY_NAME)
                            } else {
                                self.args.get(index - 1).map(String::as_str)
                            }
                        } else {
                            runtime_variable(name)
                                .or_else(|| env_get(&env, name).map(String::as_str))
                        }
                    })?;
                    append_text(&mut result, &value.to_string())?;
                }
                WordPart::AllArgs => return Err(Error::Env("\"$@\" requires a word list".into())),
            }
        }
        Ok(result)
    }

    fn expand_text<'text>(
        &self,
        text: &'text str,
        _routes: &Routes,
    ) -> Result<Cow<'text, str>, Error> {
        if !text.contains('$') {
            return Ok(Cow::Borrowed(text));
        }
        let variables = inspect_references(text, self.args.len())?;
        let set_error = RefCell::new(None);
        let mut options = ExpandOptions::new()
            .with_max_depth(64)
            .with_max_input_bytes(INTERMEDIATE_LIMIT)
            .with_max_output_bytes(INTERMEDIATE_LIMIT)
            .with_get(|key| {
                runtime_variable(key)
                    .map(str::to_owned)
                    .or_else(|| env_get(&self.env.borrow(), key).cloned())
            })
            .with_set(|key, value| {
                self.set_env(key.to_owned(), Some(value.to_owned()))
                    .map_err(|err| {
                        set_error.replace(Some(err));
                        "environment write rejected".into()
                    })
            });
        let positional = if variables.positional { self.args } else { &[] };
        options = options
            .with_unix_args(std::iter::once(KEY_NAME).chain(positional.iter().map(String::as_str)));
        let result = options.expand(&variables.text);
        drop(options);
        if let Some(err) = set_error.into_inner() {
            return Err(err);
        }
        result.map(Cow::Owned).map_err(|err| match err {
            EnvError::LimitExceeded {
                kind: LimitKind::InputBytes | LimitKind::OutputBytes,
                ..
            } => Error::IntermediateLimit,
            _ => Error::Env(err.to_string()),
        })
    }

    fn substitute(&self, script: &Block, routes: &Routes) -> Result<(i32, Vec<u8>), Error> {
        let mut sub = self.fork(Routes {
            input: routes.input.clone(),
            out: Sink::capture(Some(INTERMEDIATE_LIMIT), true),
            err: routes.err.clone(),
        });
        let code = sub.run_block(script)?;
        Ok((code, sub.routes.out.take()?.bytes))
    }
}

fn builtin_error(name: &str, message: &str) -> Error {
    Error::Builtin {
        name: name.into(),
        message: message.into(),
    }
}

fn pipe_closed(err: &Error) -> bool {
    matches!(err, Error::Io { source, .. } if source.kind() == io::ErrorKind::BrokenPipe)
}

fn stdout_stdio(sink: &Sink) -> Result<Stdio, Error> {
    if matches!(sink, Sink::Stdout) {
        Ok(Stdio::inherit())
    } else {
        sink.stdio()
    }
}

fn prefer_failure<T>(earlier: Result<T, Error>, later: Result<T, Error>) -> Result<T, Error> {
    if earlier.is_ok()
        || (!earlier.as_ref().is_err_and(cleanup_incomplete)
            && later.as_ref().is_err_and(cleanup_incomplete))
    {
        later
    } else {
        earlier
    }
}

fn cleanup_incomplete(err: &Error) -> bool {
    matches!(
        err,
        Error::Exec(neotales_exec::Error::CleanupIncomplete { .. })
    )
}

fn start_failure(code: i32, routes: &Routes) -> Result<i32, Error> {
    let message = if code == 127 {
        b"command not found\n".as_slice()
    } else {
        b"command could not be executed\n"
    };
    routes.err.write(message)?;
    Ok(code)
}

fn could_not_start(err: &io::Error) -> Option<i32> {
    match err.kind() {
        io::ErrorKind::NotFound => Some(127),
        io::ErrorKind::PermissionDenied => Some(126),
        #[cfg(unix)]
        _ if err.raw_os_error() == Some(nix::errno::Errno::ENOEXEC as i32) => Some(126),
        #[cfg(target_vendor = "apple")]
        _ if matches!(
            err.raw_os_error(),
            Some(code) if code == nix::errno::Errno::EBADEXEC as i32
                || code == nix::errno::Errno::EBADARCH as i32
        ) =>
        {
            Some(126)
        }
        // ERROR_BAD_EXE_FORMAT.
        #[cfg(windows)]
        _ if err.raw_os_error() == Some(193) => Some(126),
        _ => None,
    }
}

fn validate_key(key: &str) -> Result<(), Error> {
    if runtime_variable(key).is_some() {
        return Err(Error::ReadOnlyVariable);
    }
    if key.is_empty() || key.contains(['=', '\0']) {
        return Err(Error::Env("invalid environment key".into()));
    }
    Ok(())
}

fn write_env(env: &mut Env, key: String, value: Option<String>) -> Result<(), Error> {
    validate_key(&key)?;
    validate_value(value.as_deref())?;
    replace_binding(env, key, value);
    Ok(())
}

fn validate_value(value: Option<&str>) -> Result<(), Error> {
    if value.is_some_and(|value| value.contains('\0')) {
        return Err(Error::Env("invalid environment value".into()));
    }
    Ok(())
}

fn replace_binding(env: &mut Env, key: String, value: Option<String>) {
    if let Some(value) = value {
        env_insert(env, key, value);
    } else {
        env_remove(env, &key);
    }
}

fn entry_bytes(key: &str, value: &str) -> usize {
    key.len().saturating_add(value.len()).saturating_add(2)
}

fn names_equal(left: &str, right: &str) -> bool {
    if cfg!(windows) {
        left.eq_ignore_ascii_case(right)
    } else {
        left == right
    }
}

fn runtime_variable(key: &str) -> Option<&'static str> {
    [
        ("VAEL_OS", std::env::consts::OS),
        ("VAEL_ARCH", std::env::consts::ARCH),
        ("VAEL_OS_FAMILY", std::env::consts::FAMILY),
        ("VAEL_EXE_SUFFIX", std::env::consts::EXE_SUFFIX),
        ("VAEL_PATH_SEP", std::path::MAIN_SEPARATOR_STR),
    ]
    .into_iter()
    .find_map(|(name, value)| names_equal(name, key).then_some(value))
}

fn env_insert(env: &mut Env, key: String, value: String) {
    #[cfg(windows)]
    env_remove(env, &key);
    env.insert(key, value);
}

fn env_remove(env: &mut Env, key: &str) {
    #[cfg(windows)]
    env.retain(|candidate, _| !names_equal(candidate, key));
    #[cfg(not(windows))]
    env.remove(key);
}

pub(crate) fn env_get<'a>(env: &'a Env, key: &str) -> Option<&'a String> {
    env.get(key).or_else(|| {
        if cfg!(windows) {
            env.iter()
                .find_map(|(candidate, value)| names_equal(candidate, key).then_some(value))
        } else {
            None
        }
    })
}

struct References<'a> {
    text: Cow<'a, str>,
    positional: bool,
}

fn inspect_references(text: &str, count: usize) -> Result<References<'_>, Error> {
    let mut positional = false;
    let mut rewritten = String::new();
    let mut start = 0;
    let mut i = 0;
    let bytes = text.as_bytes();
    while let Some(&ch) = bytes.get(i) {
        if ch == b'\\' {
            i += 2;
            continue;
        }
        if ch != b'$' {
            i += 1;
            continue;
        }
        let tail = &text[i + 1..];
        match tail.as_bytes().first() {
            Some(b'$') => i += 1,
            Some(b'#') => {
                rewritten.push_str(&text[start..i]);
                rewritten.push_str(&count.to_string());
                start = i + 2;
                i += 1;
            }
            Some(b'0'..=b'9') => positional = true,
            Some(b'{') => {
                let name = &tail[1..];
                positional |= name.starts_with(|c: char| c.is_ascii_digit());
                let end = name
                    .bytes()
                    .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
                    .count();
                if name[end..].starts_with(":=") && runtime_variable(&name[..end]).is_some() {
                    return Err(Error::ReadOnlyVariable);
                }
            }
            _ => {}
        }
        i += 1;
    }
    let text = if start == 0 {
        Cow::Borrowed(text)
    } else {
        rewritten.push_str(&text[start..]);
        Cow::Owned(rewritten)
    };
    Ok(References { text, positional })
}

fn compare_values(left: &str, op: CompareOp, right: &str) -> bool {
    let a = left.trim();
    let b = right.trim();
    let ord = match (a.parse::<i128>(), b.parse::<i128>()) {
        (Ok(a), Ok(b)) => a.cmp(&b),
        _ => match (a.parse::<f64>(), b.parse::<f64>()) {
            (Ok(a), Ok(b)) if a.is_finite() && b.is_finite() => {
                a.partial_cmp(&b).unwrap_or_else(|| left.cmp(right))
            }
            _ => left.cmp(right),
        },
    };
    match op {
        CompareOp::Eq => ord.is_eq(),
        CompareOp::Ne => !ord.is_eq(),
        CompareOp::Lt => ord.is_lt(),
        CompareOp::Le => !ord.is_gt(),
        CompareOp::Gt => ord.is_gt(),
        CompareOp::Ge => !ord.is_lt(),
    }
}

fn charge_word(bytes: usize, word: &str) -> Result<usize, Error> {
    bytes
        .checked_add(word.len().saturating_add(1))
        .filter(|&total| total <= INTERMEDIATE_LIMIT)
        .ok_or(Error::IntermediateLimit)
}

fn append_text(to: &mut String, text: &str) -> Result<(), Error> {
    if text.len() > INTERMEDIATE_LIMIT.saturating_sub(to.len()) {
        return Err(Error::IntermediateLimit);
    }
    to.push_str(text);
    Ok(())
}

fn read_text(path: &Path, cap: usize, limits: &Limits) -> Result<String, Error> {
    limits.check()?;
    let file = File::open(path).map_err(io_error)?;
    let bytes = read_bounded(file, cap, limits)?;
    String::from_utf8(bytes).map_err(|_| io_error(io::ErrorKind::InvalidData.into()))
}

fn split_lines(bytes: &[u8]) -> impl Iterator<Item = String> {
    bytes.split_inclusive(|&byte| byte == b'\n').map(|line| {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(line)).into_owned()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_executable_errors_cannot_start() {
        #[cfg(unix)]
        assert_eq!(
            could_not_start(&io::Error::from_raw_os_error(
                nix::errno::Errno::ENOEXEC as i32
            )),
            Some(126)
        );
        #[cfg(target_vendor = "apple")]
        for error in [nix::errno::Errno::EBADEXEC, nix::errno::Errno::EBADARCH] {
            assert_eq!(
                could_not_start(&io::Error::from_raw_os_error(error as i32)),
                Some(126)
            );
        }
        assert_eq!(could_not_start(&io::Error::other("unrelated")), None);
    }

    // Inject the supervisor error to exercise ordering without relying on an OS kill failure.
    #[test]
    fn draining_stage_failures_preserves_incomplete_cleanup() {
        let incomplete = || {
            Error::Exec(neotales_exec::Error::CleanupIncomplete {
                cause: Box::new(neotales_exec::Error::EmptyCommand),
            })
        };
        for (earlier, later) in [
            (incomplete(), Error::Timeout),
            (Error::Timeout, incomplete()),
        ] {
            assert!(
                prefer_failure::<()>(Err(earlier), Err(later))
                    .as_ref()
                    .is_err_and(cleanup_incomplete)
            );
        }
    }
}
