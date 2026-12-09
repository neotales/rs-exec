//! Script runner, builtins, environment expansion, pipelines, and I/O redirection.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::rc::Rc;
use std::thread::{self, JoinHandle};

use neotales_dotenv::QuoteStyle;
use neotales_env::ExpandOptions;
use neotales_exec::Command;
use neotales_gotmpl::Value;

use crate::ast::{
    CommandExpr, CompareOp, Condition, IfExpr, List, ListOp, MAX_NESTING_DEPTH, Node, Pipeline,
    Redirect, Script, SwitchExpr, TestOp, TryExpr, Word, WordPart,
};
use crate::builtins::{is_fallback_builtin, run_fallback};
use crate::error::Error;
use crate::path::resolve_in_env_path;
use crate::template::render_template;

/// The default file extension recognized for portable scripts.
pub const DEFAULT_EXTENSION: &str = ".vrun";

/// The result of executing a portable script.
#[derive(Clone, Eq, PartialEq)]
pub struct ScriptOutput {
    /// Exit code of the last statement executed (or `0` for an empty script).
    pub code: i32,
    /// Captured standard output bytes (empty when running with inherited stdio).
    pub stdout: Vec<u8>,
    /// Captured standard error bytes (empty when running with inherited stdio).
    pub stderr: Vec<u8>,
    /// Final environment variables after all top-level `export` and `dotenv` commands ran.
    pub env: BTreeMap<String, String>,
}

impl fmt::Debug for ScriptOutput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ScriptOutput")
            .field("code", &self.code)
            .field("stdout", &self.stdout)
            .field("stderr", &self.stderr)
            .field("env_count", &self.env.len())
            .finish_non_exhaustive()
    }
}

impl ScriptOutput {
    /// Whether the script finished with exit code `0`.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.code == 0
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

    /// Standard output split into lines.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        split_lines(&self.stdout)
    }

    /// Standard error split into lines.
    #[must_use]
    pub fn error_lines(&self) -> Vec<String> {
        split_lines(&self.stderr)
    }
}

/// Configures and executes portable `.vrun` scripts.
#[derive(Clone)]
pub struct Runner {
    env: BTreeMap<String, String>,
    cwd: Option<PathBuf>,
    args: Vec<String>,
    data: BTreeMap<String, Value>,
    extension: String,
    templates: bool,
    fail_fast: bool,
    max_output_bytes: Option<usize>,
}

impl fmt::Debug for Runner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Runner")
            .field("cwd", &self.cwd)
            .field("args", &self.args)
            .field("extension", &self.extension)
            .field("templates", &self.templates)
            .field("fail_fast", &self.fail_fast)
            .field("max_output_bytes", &self.max_output_bytes)
            .field("env_count", &self.env.len())
            .field("data_count", &self.data.len())
            .finish_non_exhaustive()
    }
}

impl Default for Runner {
    fn default() -> Self {
        Self::new()
    }
}

impl Runner {
    /// Creates a new runner seeded with the current process environment and `.vrun` extension.
    ///
    /// On Windows, if `C:\Program Files\Git\usr\bin` exists on disk, it is included in `PATH`
    /// after any OpenSSH directory so system OpenSSH takes precedence over Git's bundled `ssh`.
    #[must_use]
    pub fn new() -> Self {
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut env: BTreeMap<String, String> = std::env::vars().collect();
        #[cfg(windows)]
        crate::path::augment_windows_env_path(&mut env);

        Self {
            env,
            cwd: None,
            args: Vec::new(),
            data: BTreeMap::new(),
            extension: DEFAULT_EXTENSION.to_owned(),
            templates: true,
            fail_fast: false,
            max_output_bytes: None,
        }
    }

    /// Sets the working directory for the script and relative `dotenv` / redirection paths.
    #[must_use]
    pub fn current_dir(mut self, dir: impl AsRef<Path>) -> Self {
        self.cwd = Some(dir.as_ref().to_path_buf());
        self
    }

    /// Sets an initial environment variable for the script.
    #[must_use]
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        env_insert(&mut self.env, key.into(), value.into());
        self
    }

    /// Sets multiple initial environment variables for the script.
    #[must_use]
    pub fn envs<I, K, V>(mut self, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        for (key, value) in vars {
            env_insert(&mut self.env, key.into(), value.into());
        }
        self
    }

    /// Removes an environment variable from the runner's initial environment.
    #[must_use]
    pub fn env_remove(mut self, key: &str) -> Self {
        env_remove(&mut self.env, key);
        self
    }

    /// Clears all initial environment variables from the runner.
    #[must_use]
    pub fn env_clear(mut self) -> Self {
        self.env.clear();
        self
    }

    /// Appends one positional script argument (available as `$1`, `$2`, ... and `.args`).
    #[must_use]
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Appends positional script arguments.
    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Splits `command_line` with [`neotales_args::split()`] and appends the resulting arguments.
    #[must_use]
    pub fn args_line(self, command_line: &str) -> Self {
        self.args(neotales_args::split(command_line))
    }

    /// Adds a custom key/value to the `gotmpl` data model.
    #[must_use]
    pub fn data(mut self, key: impl Into<String>, value: Value) -> Self {
        self.data.insert(key.into(), value);
        self
    }

    /// Sets the script file extension recognised by [`Runner::is_script_file`] and
    /// [`Runner::run_script`] / [`Runner::output_script`].
    ///
    /// A leading `.` is added automatically when omitted.
    #[must_use]
    pub fn extension(mut self, ext: impl Into<String>) -> Self {
        let ext = ext.into();
        if ext.is_empty() || ext.starts_with('.') {
            self.extension = ext;
        } else {
            self.extension = format!(".{ext}");
        }
        self
    }

    /// Enables or disables `gotmpl` pre-rendering (enabled by default).
    ///
    /// Templates render raw `.vrun` source before parsing, so untrusted values should be passed via
    /// runtime environment variables (`$VAR`) or positional arguments (`$1`) rather than interpolated
    /// into source with `{{ ... }}`.
    #[must_use]
    pub const fn templates(mut self, enabled: bool) -> Self {
        self.templates = enabled;
        self
    }

    /// Stops executing further top-level statements when a statement returns a non-zero exit code.
    #[must_use]
    pub const fn fail_fast(mut self, enabled: bool) -> Self {
        self.fail_fast = enabled;
        self
    }

    /// Limits the number of captured bytes retained per stream (`stdout` and `stderr`) across a
    /// script execution.
    ///
    /// Excess subprocess output continues to be drained and discarded so children cannot deadlock.
    #[must_use]
    pub const fn max_output_bytes(mut self, limit: usize) -> Self {
        self.max_output_bytes = Some(limit);
        self
    }

    /// Returns the configured script file extension (default `".vrun"`).
    #[must_use]
    pub fn get_extension(&self) -> &str {
        &self.extension
    }

    /// Reports whether `text` names a script file according to the configured extension.
    ///
    /// A single-line string whose trimmed text ends with [`Runner::get_extension`] is treated as a
    /// script path. Multi-line strings are always treated as inline script source.
    #[must_use]
    pub fn is_script_file(&self, text: &str) -> bool {
        if self.extension.is_empty() || text.contains('\n') || text.contains('\r') {
            return false;
        }
        text.trim().ends_with(&self.extension)
    }

    /// Renders `gotmpl` expressions in `source` using the runner's model without executing it.
    ///
    /// Note that template output is parsed as `.vrun` script source during execution; pass untrusted
    /// inputs as runtime environment variables (`$VAR`) or positional arguments (`$1`) instead of
    /// interpolating them via `{{ ... }}`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Template`] if template parsing or rendering fails, or [`Error::Io`] if
    /// the current working directory cannot be determined.
    pub fn render(&self, source: &str) -> Result<String, Error> {
        if !self.templates {
            return Ok(source.to_owned());
        }
        let cwd = self.resolved_cwd()?;
        render_template(source, &self.env, &cwd, &self.args, &self.data)
    }

    /// Renders, parses, and runs inline script `source`, inheriting unredirected stdio.
    ///
    /// # Errors
    ///
    /// Returns template, parse, environment, I/O, builtin, or command execution errors.
    pub fn run(&self, source: &str) -> Result<ScriptOutput, Error> {
        self.execute(source, false)
    }

    /// Renders, parses, and runs inline script `source`, capturing unredirected stdout and stderr.
    ///
    /// # Errors
    ///
    /// Returns template, parse, environment, I/O, builtin, or command execution errors.
    pub fn output(&self, source: &str) -> Result<ScriptOutput, Error> {
        self.execute(source, true)
    }

    /// Reads a script file from `path` and runs it with inherited stdio.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] if the file cannot be read, or any error from [`Runner::run`].
    pub fn run_file(&self, path: impl AsRef<Path>) -> Result<ScriptOutput, Error> {
        let source = read_script_file(path.as_ref())?;
        self.run(&source)
    }

    /// Reads a script file from `path` and runs it while capturing stdout and stderr.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] if the file cannot be read, or any error from [`Runner::output`].
    pub fn output_file(&self, path: impl AsRef<Path>) -> Result<ScriptOutput, Error> {
        let source = read_script_file(path.as_ref())?;
        self.output(&source)
    }

    /// Runs `text` as a file when [`Runner::is_script_file`] is true, or as inline source
    /// otherwise, inheriting stdio.
    ///
    /// # Errors
    ///
    /// Returns any file I/O, template, parse, or execution error.
    pub fn run_script(&self, text: &str) -> Result<ScriptOutput, Error> {
        if self.is_script_file(text) {
            self.run_file(text.trim())
        } else {
            self.run(text)
        }
    }

    /// Runs `text` as a file when [`Runner::is_script_file`] is true, or as inline source
    /// otherwise, capturing stdout and stderr.
    ///
    /// # Errors
    ///
    /// Returns any file I/O, template, parse, or execution error.
    pub fn output_script(&self, text: &str) -> Result<ScriptOutput, Error> {
        if self.is_script_file(text) {
            self.output_file(text.trim())
        } else {
            self.output(text)
        }
    }

    fn resolved_cwd(&self) -> Result<PathBuf, Error> {
        match &self.cwd {
            Some(dir) => Ok(dir.clone()),
            None => std::env::current_dir().map_err(|source| Error::Io { path: None, source }),
        }
    }

    fn execute(&self, source: &str, capture: bool) -> Result<ScriptOutput, Error> {
        let cwd = self.resolved_cwd()?;
        let rendered: Cow<'_, str> = if self.templates && source.contains("{{") {
            Cow::Owned(render_template(
                source, &self.env, &cwd, &self.args, &self.data,
            )?)
        } else {
            Cow::Borrowed(source)
        };
        let script = Script::parse(&rendered)?;

        let mut state = ExecState {
            env: Rc::new(RefCell::new(self.env.clone())),
            cwd,
            dir_stack: Vec::new(),
            old_cwd: None,
            args: self.args.clone(),
            stdout: Vec::new(),
            stderr: Vec::new(),
            capture_stdout: capture,
            capture_stderr: capture,
            max_output_bytes: self.max_output_bytes,
            fail_fast: self.fail_fast,
            stdin_bytes: None,
            exited: None,
            breaking: false,
            last_subst_code: Cell::new(None),
            depth: 0,
        };
        state.set_exit_code(0);

        let code = state.run_script(&script)?;
        let env =
            Rc::try_unwrap(state.env).map_or_else(|rc| rc.borrow().clone(), RefCell::into_inner);
        Ok(ScriptOutput {
            code: state.exited.unwrap_or(code),
            stdout: state.stdout,
            stderr: state.stderr,
            env,
        })
    }
}

// The capture and control-flow flags are independent toggles, not states of one machine.
#[allow(clippy::struct_excessive_bools)]
struct ExecState {
    env: Rc<RefCell<BTreeMap<String, String>>>,
    cwd: PathBuf,
    dir_stack: Vec<PathBuf>,
    old_cwd: Option<PathBuf>,
    args: Vec<String>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    capture_stdout: bool,
    capture_stderr: bool,
    max_output_bytes: Option<usize>,
    fail_fast: bool,
    stdin_bytes: Option<Vec<u8>>,
    exited: Option<i32>,
    breaking: bool,
    last_subst_code: Cell<Option<i32>>,
    depth: usize,
}

impl ExecState {
    fn check_depth(&self) -> Result<(), Error> {
        if self.depth >= MAX_NESTING_DEPTH {
            return Err(Error::Builtin {
                name: "script".to_owned(),
                message: format!("maximum nesting depth ({MAX_NESTING_DEPTH}) exceeded"),
            });
        }
        Ok(())
    }

    fn fork_subshell(
        &self,
        capture_stdout: bool,
        capture_stderr: bool,
        stdin_bytes: Option<Vec<u8>>,
        depth: usize,
    ) -> Self {
        Self {
            env: Rc::new(RefCell::new(self.env.borrow().clone())),
            cwd: self.cwd.clone(),
            dir_stack: self.dir_stack.clone(),
            old_cwd: self.old_cwd.clone(),
            args: self.args.clone(),
            stdout: Vec::new(),
            stderr: Vec::new(),
            capture_stdout,
            capture_stderr,
            max_output_bytes: self.max_output_bytes,
            fail_fast: self.fail_fast,
            stdin_bytes,
            exited: None,
            breaking: false,
            last_subst_code: Cell::new(None),
            depth,
        }
    }

    fn set_exit_code(&self, code: i32) {
        env_insert(
            &mut self.env.borrow_mut(),
            "EXIT_CODE".to_owned(),
            code.to_string(),
        );
    }

    fn run_script(&mut self, script: &Script) -> Result<i32, Error> {
        let mut last_code = 0;
        for list in &script.statements {
            last_code = self.run_list(list)?;
            self.set_exit_code(last_code);
            if self.exited.is_some() || self.breaking || (self.fail_fast && last_code != 0) {
                break;
            }
        }
        Ok(self.exited.unwrap_or(last_code))
    }

    fn run_list(&mut self, list: &List) -> Result<i32, Error> {
        let mut code = self.run_pipeline(&list.first)?;
        self.set_exit_code(code);
        if self.exited.is_some() || self.breaking {
            return Ok(code);
        }
        for (op, pipeline) in &list.rest {
            let should_run = match op {
                ListOp::And => code == 0,
                ListOp::Or => code != 0,
            };
            if should_run {
                code = self.run_pipeline(pipeline)?;
                self.set_exit_code(code);
                if self.exited.is_some() || self.breaking {
                    return Ok(code);
                }
            }
        }
        Ok(code)
    }

    fn run_pipeline(&mut self, pipeline: &Pipeline) -> Result<i32, Error> {
        if pipeline.stages.len() == 1 {
            return self.run_node(&pipeline.stages[0]);
        }

        // Fast path: when every stage is an external command with a static command name, wire
        // them through `neotales_exec::Pipeline` so all stages run concurrently without pipe
        // buffering limits.
        let external = try_as_external_commands(&pipeline.stages, &self.env.borrow(), &self.cwd);
        if let Some(commands) = external {
            return self.run_external_pipeline(&commands);
        }

        // Mixed pipeline (contains a group `( ... )`, `if`, or builtin stage): run stage by stage.
        let mut next_stdin = self.stdin_bytes.take();
        let mut last_code = 0;
        let last_idx = pipeline.stages.len() - 1;

        for (index, stage) in pipeline.stages.iter().enumerate() {
            let is_last = index == last_idx;
            let mut sub = Self {
                env: Rc::clone(&self.env),
                cwd: self.cwd.clone(),
                dir_stack: self.dir_stack.clone(),
                old_cwd: self.old_cwd.clone(),
                args: self.args.clone(),
                stdout: Vec::new(),
                stderr: Vec::new(),
                capture_stdout: !is_last || self.capture_stdout,
                capture_stderr: self.capture_stderr,
                max_output_bytes: self.max_output_bytes,
                fail_fast: self.fail_fast,
                stdin_bytes: next_stdin.take(),
                exited: None,
                breaking: false,
                last_subst_code: Cell::new(None),
                depth: self.depth + 1,
            };
            last_code = sub.run_node(stage)?;
            self.cwd = sub.cwd;
            self.dir_stack = sub.dir_stack;
            self.old_cwd = sub.old_cwd;
            append_output(&mut self.stderr, sub.stderr, self.max_output_bytes);
            if is_last {
                append_output(&mut self.stdout, sub.stdout, self.max_output_bytes);
            } else {
                next_stdin = Some(sub.stdout);
            }
            if let Some(code) = sub.exited {
                self.exited = Some(code);
                last_code = code;
                break;
            }
            if sub.breaking {
                self.breaking = true;
                break;
            }
        }

        Ok(last_code)
    }

    fn run_external_pipeline(&mut self, exprs: &[&CommandExpr]) -> Result<i32, Error> {
        let mut writers = WriterGuard::default();
        let mut built: Vec<Command> = Vec::with_capacity(exprs.len());
        let last_idx = exprs.len() - 1;

        for (index, expr) in exprs.iter().enumerate() {
            let is_first = index == 0;
            let is_last = index == last_idx;
            let piped_in = if is_first {
                self.stdin_bytes.take()
            } else {
                None
            };
            let program = self.expand_word(&expr.words[0])?;
            let item = self.build_external_command(
                &program,
                &expr.words[1..],
                &expr.redirects,
                is_first,
                is_last,
                piped_in,
                &mut writers,
            )?;
            built.push(item.command);
        }

        let mut iter = built.into_iter();
        let first = iter.next().expect("pipeline has at least one stage");
        let mut exec_pipe = first.pipe(iter.next().expect("pipeline has at least two stages"));
        for next in iter {
            exec_pipe = exec_pipe.pipe(next);
        }
        if let Some(limit) = self.max_output_bytes {
            exec_pipe = exec_pipe.max_output_bytes(limit);
        }

        let result = exec_pipe.exec();
        writers.join_all();
        let output = match result {
            Ok(output) => output,
            Err(error) => {
                if let Some(code) = unstartable_program_code(&error) {
                    self.report_start_failure(&error);
                    return Ok(code);
                }
                return Err(Error::Exec(error));
            }
        };

        if self.capture_stdout {
            append_output(&mut self.stdout, output.stdout, self.max_output_bytes);
        }
        if self.capture_stderr {
            for stage in output.stages {
                append_output(&mut self.stderr, stage.stderr, self.max_output_bytes);
            }
        }
        Ok(output.code)
    }

    fn run_node(&mut self, node: &Node) -> Result<i32, Error> {
        match node {
            Node::Command(expr) => self.run_command(expr),
            Node::Group { script, redirects } => self.run_group(script, redirects),
            Node::If(if_expr) => self.run_if(if_expr),
            Node::Try(try_expr) => self.run_try(try_expr),
            Node::Switch(switch_expr) => self.run_switch(switch_expr),
            Node::Break => {
                self.breaking = true;
                Ok(0)
            }
        }
    }

    fn run_switch(&mut self, switch_expr: &SwitchExpr) -> Result<i32, Error> {
        self.check_depth()?;

        if switch_expr.redirects.is_empty() {
            self.depth += 1;
            let result = self.run_switch_arms(switch_expr);
            self.depth -= 1;
            return result;
        }

        let io = self.collect_block_redirects(&switch_expr.redirects)?;
        let capture_stdout = self.capture_stdout || !io.stdout_targets.is_empty();
        let capture_stderr = self.capture_stderr || !io.stderr_targets.is_empty();
        let mut sub = Self {
            env: Rc::clone(&self.env),
            cwd: self.cwd.clone(),
            dir_stack: self.dir_stack.clone(),
            old_cwd: self.old_cwd.clone(),
            args: self.args.clone(),
            stdout: Vec::new(),
            stderr: Vec::new(),
            capture_stdout,
            capture_stderr,
            max_output_bytes: self.max_output_bytes,
            fail_fast: self.fail_fast,
            stdin_bytes: io.stdin_data,
            exited: None,
            breaking: false,
            last_subst_code: Cell::new(None),
            depth: self.depth + 1,
        };
        let code = sub.run_switch_arms(switch_expr)?;
        self.cwd = sub.cwd;
        self.dir_stack = sub.dir_stack;
        self.old_cwd = sub.old_cwd;
        self.exited = sub.exited;
        self.breaking = sub.breaking;
        self.flush_block_outputs(
            &io.stdout_targets,
            &io.stderr_targets,
            sub.stdout,
            sub.stderr,
        )?;
        Ok(code)
    }

    /// Expands the switch subject once, then runs the matching arm and any arms it falls through
    /// into. `break` only stops this switch; it is cleared before control returns.
    fn run_switch_arms(&mut self, switch_expr: &SwitchExpr) -> Result<i32, Error> {
        let subject = self.expand_word(&switch_expr.subject)?;
        let mut matched = None;
        'arms: for (index, arm) in switch_expr.arms.iter().enumerate() {
            if arm.is_default {
                continue;
            }
            for label in &arm.labels {
                if self.expand_word(label)? == subject {
                    matched = Some(index);
                    break 'arms;
                }
            }
        }
        let Some(first) =
            matched.or_else(|| switch_expr.arms.iter().position(|arm| arm.is_default))
        else {
            return Ok(0);
        };

        let mut index = first;
        let mut status = 0;
        loop {
            let arm = &switch_expr.arms[index];
            self.breaking = false;
            for list in &arm.body.statements {
                let code = self.run_list(list)?;
                if self.breaking || self.exited.is_some() {
                    break;
                }
                status = code;
                self.set_exit_code(status);
                if self.fail_fast && status != 0 {
                    break;
                }
            }

            let broke = self.breaking;
            self.breaking = false;
            if self.exited.is_some() || broke {
                break;
            }
            if arm.fallthrough && index + 1 < switch_expr.arms.len() {
                index += 1;
                continue;
            }
            break;
        }

        Ok(status)
    }

    fn run_try(&mut self, try_expr: &TryExpr) -> Result<i32, Error> {
        self.check_depth()?;

        if try_expr.redirects.is_empty() {
            self.depth += 1;
            let result = self.run_try_bodies(try_expr);
            self.depth -= 1;
            return result;
        }

        let io = self.collect_block_redirects(&try_expr.redirects)?;
        let capture_stdout = self.capture_stdout || !io.stdout_targets.is_empty();
        let capture_stderr = self.capture_stderr || !io.stderr_targets.is_empty();
        let mut sub = Self {
            env: Rc::clone(&self.env),
            cwd: self.cwd.clone(),
            dir_stack: self.dir_stack.clone(),
            old_cwd: self.old_cwd.clone(),
            args: self.args.clone(),
            stdout: Vec::new(),
            stderr: Vec::new(),
            capture_stdout,
            capture_stderr,
            max_output_bytes: self.max_output_bytes,
            fail_fast: self.fail_fast,
            stdin_bytes: io.stdin_data,
            exited: None,
            breaking: false,
            last_subst_code: Cell::new(None),
            depth: self.depth + 1,
        };
        let code = sub.run_try_bodies(try_expr)?;
        self.cwd = sub.cwd;
        self.dir_stack = sub.dir_stack;
        self.old_cwd = sub.old_cwd;
        self.exited = sub.exited;
        self.breaking = sub.breaking;
        self.flush_block_outputs(
            &io.stdout_targets,
            &io.stderr_targets,
            sub.stdout,
            sub.stderr,
        )?;
        Ok(code)
    }

    /// Runs the `try` body, stopping at the first statement that fails, then the first matching
    /// catch arm. A hard error (`Err`) or an explicit `exit` is never converted into a catch.
    fn run_try_bodies(&mut self, try_expr: &TryExpr) -> Result<i32, Error> {
        let saved_fail_fast = self.fail_fast;
        self.fail_fast = true;
        let body = self.run_script(&try_expr.body);
        self.fail_fast = saved_fail_fast;
        let body_code = body?;

        if self.exited.is_some() || self.breaking || body_code == 0 {
            return Ok(body_code);
        }

        let arm = try_expr
            .catches
            .iter()
            .find(|arm| arm.codes.is_empty() || arm.codes.contains(&body_code));
        match arm {
            Some(arm) => self.run_script(&arm.body),
            None => Ok(body_code),
        }
    }

    fn run_if(&mut self, if_expr: &IfExpr) -> Result<i32, Error> {
        self.check_depth()?;
        let mut chosen: Option<&Script> = None;
        for branch in &if_expr.branches {
            if self.eval_condition(&branch.condition)? {
                chosen = Some(&branch.body);
                break;
            }
        }
        if chosen.is_none() {
            chosen = if_expr.else_branch.as_ref();
        }
        let Some(body) = chosen else {
            return Ok(0);
        };

        if if_expr.redirects.is_empty() {
            self.depth += 1;
            let res = self.run_script(body);
            self.depth -= 1;
            return res;
        }

        let io = self.collect_block_redirects(&if_expr.redirects)?;
        let capture_stdout = self.capture_stdout || !io.stdout_targets.is_empty();
        let capture_stderr = self.capture_stderr || !io.stderr_targets.is_empty();
        let mut sub = Self {
            env: Rc::clone(&self.env),
            cwd: self.cwd.clone(),
            dir_stack: self.dir_stack.clone(),
            old_cwd: self.old_cwd.clone(),
            args: self.args.clone(),
            stdout: Vec::new(),
            stderr: Vec::new(),
            capture_stdout,
            capture_stderr,
            max_output_bytes: self.max_output_bytes,
            fail_fast: self.fail_fast,
            stdin_bytes: io.stdin_data,
            exited: None,
            breaking: false,
            last_subst_code: Cell::new(None),
            depth: self.depth + 1,
        };
        let code = sub.run_script(body)?;
        self.cwd = sub.cwd;
        self.dir_stack = sub.dir_stack;
        self.old_cwd = sub.old_cwd;
        self.exited = sub.exited;
        self.breaking = sub.breaking;
        self.flush_block_outputs(
            &io.stdout_targets,
            &io.stderr_targets,
            sub.stdout,
            sub.stderr,
        )?;
        Ok(code)
    }

    fn eval_condition(&mut self, condition: &Condition) -> Result<bool, Error> {
        self.check_depth()?;
        match condition {
            Condition::Bool(value) => Ok(*value),
            Condition::Not(inner) => {
                self.depth += 1;
                let res = self.eval_condition(inner);
                self.depth -= 1;
                Ok(!res?)
            }
            Condition::And(left, right) => {
                self.depth += 1;
                let left_res = self.eval_condition(left);
                let ok = match left_res {
                    Ok(true) => self.eval_condition(right),
                    other => other,
                };
                self.depth -= 1;
                ok
            }
            Condition::Or(left, right) => {
                self.depth += 1;
                let left_res = self.eval_condition(left);
                let ok = match left_res {
                    Ok(false) => self.eval_condition(right),
                    other => other,
                };
                self.depth -= 1;
                ok
            }
            Condition::Test { op, operand } => {
                let value = self.expand_word(operand)?;
                Ok(match op {
                    TestOp::Exists => self.resolve_path(&value).exists(),
                    TestOp::File => self.resolve_path(&value).is_file(),
                    TestOp::Dir => self.resolve_path(&value).is_dir(),
                    TestOp::Empty => value.is_empty(),
                    TestOp::NonEmpty => !value.is_empty(),
                })
            }
            Condition::Compare { left, op, right } => {
                let left_val = self.expand_word(left)?;
                let right_val = self.expand_word(right)?;
                Ok(compare_values(&left_val, *op, &right_val))
            }
            Condition::Command(pipeline) => {
                let code = self.run_pipeline(pipeline)?;
                Ok(code == 0)
            }
        }
    }

    fn run_group(&mut self, script: &Script, redirects: &[Redirect]) -> Result<i32, Error> {
        self.check_depth()?;
        let io = self.collect_block_redirects(redirects)?;
        let capture_stdout = self.capture_stdout || !io.stdout_targets.is_empty();
        let capture_stderr = self.capture_stderr || !io.stderr_targets.is_empty();
        let mut sub = self.fork_subshell(
            capture_stdout,
            capture_stderr,
            io.stdin_data,
            self.depth + 1,
        );
        let code = sub.run_script(script)?;

        self.flush_block_outputs(
            &io.stdout_targets,
            &io.stderr_targets,
            sub.stdout,
            sub.stderr,
        )?;
        Ok(code)
    }

    fn collect_block_redirects(&mut self, redirects: &[Redirect]) -> Result<BlockRedirects, Error> {
        let mut stdin_data = self.stdin_bytes.take();
        let mut stdout_targets: Vec<(PathBuf, bool)> = Vec::new();
        let mut stderr_targets: Vec<(PathBuf, bool)> = Vec::new();

        for redirect in redirects {
            match redirect {
                Redirect::StdoutCreate(word) => {
                    stdout_targets.push((self.resolve_redirect_path(word)?, false));
                }
                Redirect::StdoutAppend(word) => {
                    stdout_targets.push((self.resolve_redirect_path(word)?, true));
                }
                Redirect::StderrCreate(word) => {
                    stderr_targets.push((self.resolve_redirect_path(word)?, false));
                }
                Redirect::StderrAppend(word) => {
                    stderr_targets.push((self.resolve_redirect_path(word)?, true));
                }
                Redirect::StdinFile(word) => {
                    let path = self.resolve_redirect_path(word)?;
                    let bytes = std::fs::read(&path).map_err(|source| Error::Io {
                        path: Some(path),
                        source,
                    })?;
                    stdin_data = Some(bytes);
                }
                Redirect::StdinCommand(inner) => {
                    self.check_depth()?;
                    let mut sub =
                        self.fork_subshell(true, self.capture_stderr, None, self.depth + 1);
                    let _ = sub.run_script(inner)?;
                    append_output(&mut self.stderr, sub.stderr, self.max_output_bytes);
                    stdin_data = Some(sub.stdout);
                }
            }
        }

        Ok(BlockRedirects {
            stdin_data,
            stdout_targets,
            stderr_targets,
        })
    }

    fn flush_block_outputs(
        &mut self,
        stdout_targets: &[(PathBuf, bool)],
        stderr_targets: &[(PathBuf, bool)],
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    ) -> Result<(), Error> {
        if stdout_targets.is_empty() {
            if self.capture_stdout {
                append_output(&mut self.stdout, stdout, self.max_output_bytes);
            } else if !stdout.is_empty() {
                let _ = std::io::stdout().write_all(&stdout);
            }
        } else {
            write_redirect_targets(stdout_targets, &stdout)?;
        }

        if stderr_targets.is_empty() {
            if self.capture_stderr {
                append_output(&mut self.stderr, stderr, self.max_output_bytes);
            } else if !stderr.is_empty() {
                let _ = std::io::stderr().write_all(&stderr);
            }
        } else {
            write_redirect_targets(stderr_targets, &stderr)?;
        }

        Ok(())
    }

    fn run_command(&mut self, expr: &CommandExpr) -> Result<i32, Error> {
        let assign_count = leading_assignment_count(&expr.words);
        if assign_count > 0 {
            if assign_count == expr.words.len() {
                self.create_empty_redirect_targets(&expr.redirects)?;
                self.last_subst_code.set(None);
                for word in &expr.words {
                    let (key, maybe_value) = self.split_and_expand_assignment(word)?;
                    if let Some(value) = maybe_value {
                        env_insert(&mut self.env.borrow_mut(), key, value);
                    }
                }
                return Ok(self.last_subst_code.take().unwrap_or(0));
            }

            let stdin_bytes = self.stdin_bytes.take();
            let mut sub = self.fork_subshell(
                self.capture_stdout,
                self.capture_stderr,
                stdin_bytes,
                self.depth + 1,
            );
            for word in &expr.words[..assign_count] {
                let (key, maybe_value) = sub.split_and_expand_assignment(word)?;
                if let Some(value) = maybe_value {
                    env_insert(&mut sub.env.borrow_mut(), key, value);
                }
            }
            let rest_expr = CommandExpr {
                words: expr.words[assign_count..].to_vec(),
                redirects: expr.redirects.clone(),
            };
            let code = sub.run_command(&rest_expr)?;
            self.cwd = sub.cwd;
            self.dir_stack = sub.dir_stack;
            self.old_cwd = sub.old_cwd;
            self.exited = sub.exited;
            self.breaking = sub.breaking;
            append_output(&mut self.stdout, sub.stdout, self.max_output_bytes);
            append_output(&mut self.stderr, sub.stderr, self.max_output_bytes);
            return Ok(code);
        }

        let program = self.expand_word(&expr.words[0])?;
        if is_builtin(&program) {
            return self.run_builtin(&program, expr);
        }
        if is_fallback_builtin(&program)
            && resolve_in_env_path(&program, &self.env.borrow(), &self.cwd).is_none()
        {
            return self.run_fallback_builtin(&program, expr);
        }

        let piped_in = self.stdin_bytes.take();
        let mut writers = WriterGuard::default();
        let mut built = self.build_external_command(
            &program,
            &expr.words[1..],
            &expr.redirects,
            true,
            true,
            piped_in,
            &mut writers,
        )?;
        if let Some(limit) = self.max_output_bytes {
            built.command = built.command.max_output_bytes(limit);
        }

        let result = built.command.exec();
        writers.join_all();
        let output = match result {
            Ok(output) => output,
            Err(error) => {
                if let Some(code) = unstartable_program_code(&error) {
                    self.report_start_failure(&error);
                    return Ok(code);
                }
                return Err(Error::Exec(error));
            }
        };

        if self.capture_stdout && !built.has_stdout_redirect {
            append_output(&mut self.stdout, output.stdout, self.max_output_bytes);
        }
        if self.capture_stderr && !built.has_stderr_redirect {
            append_output(&mut self.stderr, output.stderr, self.max_output_bytes);
        }
        Ok(output.code)
    }

    /// Writes a program start failure to the script standard error, honouring output limits.
    ///
    /// The message is kept even when a `||` branch recovers from the failure, so a missing program
    /// is still diagnosable.
    fn report_start_failure(&mut self, error: &neotales_exec::Error) {
        let mut message = error.to_string();
        message.push('\n');
        if self.capture_stderr {
            append_output(
                &mut self.stderr,
                message.into_bytes(),
                self.max_output_bytes,
            );
        } else {
            let _ = std::io::stderr().write_all(message.as_bytes());
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_external_command(
        &mut self,
        program: &str,
        arg_words: &[Word],
        redirects: &[Redirect],
        is_first_in_pipeline: bool,
        capture_stdout_if_unredirected: bool,
        piped_stdin: Option<Vec<u8>>,
        writers: &mut WriterGuard,
    ) -> Result<BuiltCommand, Error> {
        let mut args = Vec::with_capacity(arg_words.len());
        for word in arg_words {
            args.push(self.expand_word(word)?);
        }

        let mut cmd = Command::new(program)
            .args(args)
            .env_clear()
            .envs(self.env.borrow().iter())
            .current_dir(&self.cwd);

        let mut has_stdin_redirect = false;
        let mut has_stdout_redirect = false;
        let mut has_stderr_redirect = false;

        for redirect in redirects {
            match redirect {
                Redirect::StdoutCreate(word) => {
                    let file = self.open_write_file(word, false)?;
                    cmd = cmd.stdout(Stdio::from(file));
                    has_stdout_redirect = true;
                }
                Redirect::StdoutAppend(word) => {
                    let file = self.open_write_file(word, true)?;
                    cmd = cmd.stdout(Stdio::from(file));
                    has_stdout_redirect = true;
                }
                Redirect::StderrCreate(word) => {
                    let file = self.open_write_file(word, false)?;
                    cmd = cmd.stderr(Stdio::from(file));
                    has_stderr_redirect = true;
                }
                Redirect::StderrAppend(word) => {
                    let file = self.open_write_file(word, true)?;
                    cmd = cmd.stderr(Stdio::from(file));
                    has_stderr_redirect = true;
                }
                Redirect::StdinFile(word) => {
                    let path = self.resolve_redirect_path(word)?;
                    let file = File::open(&path).map_err(|source| Error::Io {
                        path: Some(path),
                        source,
                    })?;
                    cmd = cmd.stdin(Stdio::from(file));
                    has_stdin_redirect = true;
                }
                Redirect::StdinCommand(inner) => {
                    self.check_depth()?;
                    let mut sub =
                        self.fork_subshell(true, self.capture_stderr, None, self.depth + 1);
                    let _ = sub.run_script(inner)?;
                    append_output(&mut self.stderr, sub.stderr, self.max_output_bytes);
                    let (stdio, handle) = pipe_bytes_to_stdio(sub.stdout)?;
                    cmd = cmd.stdin(stdio);
                    writers.push(handle);
                    has_stdin_redirect = true;
                }
            }
        }

        if !has_stdin_redirect {
            if let Some(bytes) = piped_stdin {
                let (stdio, handle) = pipe_bytes_to_stdio(bytes)?;
                cmd = cmd.stdin(stdio);
                writers.push(handle);
            } else if is_first_in_pipeline && self.capture_stdout && self.capture_stderr {
                cmd = cmd.stdin(Stdio::null());
            }
        }

        if !has_stdout_redirect && self.capture_stdout && capture_stdout_if_unredirected {
            cmd = cmd.stdout(Stdio::piped());
        }
        if !has_stderr_redirect && self.capture_stderr {
            cmd = cmd.stderr(Stdio::piped());
        }

        Ok(BuiltCommand {
            command: cmd,
            has_stdout_redirect,
            has_stderr_redirect,
        })
    }

    fn collect_redirect_targets(&self, redirects: &[Redirect]) -> Result<RedirectTargets, Error> {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        for redirect in redirects {
            match redirect {
                Redirect::StdoutCreate(word) => {
                    stdout.push((self.resolve_redirect_path(word)?, false));
                }
                Redirect::StdoutAppend(word) => {
                    stdout.push((self.resolve_redirect_path(word)?, true));
                }
                Redirect::StderrCreate(word) => {
                    stderr.push((self.resolve_redirect_path(word)?, false));
                }
                Redirect::StderrAppend(word) => {
                    stderr.push((self.resolve_redirect_path(word)?, true));
                }
                Redirect::StdinFile(_) | Redirect::StdinCommand(_) => {}
            }
        }
        Ok(RedirectTargets { stdout, stderr })
    }

    fn create_empty_redirect_targets(&self, redirects: &[Redirect]) -> Result<(), Error> {
        let targets = self.collect_redirect_targets(redirects)?;
        if !targets.stdout.is_empty() {
            write_redirect_targets(&targets.stdout, &[])?;
        }
        if !targets.stderr.is_empty() {
            write_redirect_targets(&targets.stderr, &[])?;
        }
        Ok(())
    }

    fn emit_builtin_output(
        &mut self,
        targets: &RedirectTargets,
        stdout_bytes: Vec<u8>,
    ) -> Result<(), Error> {
        if targets.stdout.is_empty() {
            if !stdout_bytes.is_empty() {
                if self.capture_stdout {
                    append_output(&mut self.stdout, stdout_bytes, self.max_output_bytes);
                } else {
                    let _ = std::io::stdout().write_all(&stdout_bytes);
                }
            }
        } else {
            write_redirect_targets(&targets.stdout, &stdout_bytes)?;
        }
        if !targets.stderr.is_empty() {
            write_redirect_targets(&targets.stderr, &[])?;
        }
        Ok(())
    }

    fn run_builtin(&mut self, name: &str, expr: &CommandExpr) -> Result<i32, Error> {
        let targets = self.collect_redirect_targets(&expr.redirects)?;

        let (code, stdout_bytes) = match name {
            "export" => (self.builtin_export(&expr.words[1..])?, Vec::new()),
            "dotenv" => (self.builtin_dotenv(&expr.words[1..])?, Vec::new()),
            "unset" => (self.builtin_unset(&expr.words[1..])?, Vec::new()),
            "cd" => self.builtin_cd(&expr.words[1..])?,
            "pwd" | "cwd" => self.builtin_pwd(name, &expr.words[1..])?,
            "pushd" => self.builtin_pushd(&expr.words[1..])?,
            "popd" => self.builtin_popd(&expr.words[1..])?,
            "exit" => (self.builtin_exit(&expr.words[1..])?, Vec::new()),
            "return" => (self.builtin_return(&expr.words[1..])?, Vec::new()),
            "true" => (0, Vec::new()),
            "false" => (1, Vec::new()),
            _ => unreachable!("is_builtin checked"),
        };

        self.emit_builtin_output(&targets, stdout_bytes)?;
        Ok(code)
    }

    fn run_fallback_builtin(&mut self, name: &str, expr: &CommandExpr) -> Result<i32, Error> {
        let mut args = Vec::with_capacity(expr.words.len().saturating_sub(1));
        for word in &expr.words[1..] {
            args.push(self.expand_word(word)?);
        }

        let io = self.collect_block_redirects(&expr.redirects)?;
        let interactive_stdin = !self.capture_stdout && !self.capture_stderr;
        let out = run_fallback(
            name,
            &args,
            io.stdin_data.as_deref(),
            &self.cwd,
            &self.env.borrow(),
            interactive_stdin,
        );
        self.flush_block_outputs(
            &io.stdout_targets,
            &io.stderr_targets,
            out.stdout,
            out.stderr,
        )?;
        Ok(out.code)
    }

    fn builtin_exit(&mut self, args: &[Word]) -> Result<i32, Error> {
        let code = match args {
            [] => env_get(&self.env.borrow(), "EXIT_CODE")
                .and_then(|value| value.trim().parse::<i32>().ok())
                .unwrap_or(0),
            [word] => {
                let raw = self.expand_word(word)?;
                raw.trim().parse::<i32>().map_err(|_| Error::Builtin {
                    name: "exit".to_owned(),
                    message: format!("invalid exit code '{raw}'"),
                })?
            }
            _ => {
                return Err(Error::Builtin {
                    name: "exit".to_owned(),
                    message: format!("expected at most 1 argument, got {}", args.len()),
                });
            }
        };
        self.set_exit_code(code);
        self.exited = Some(code);
        Ok(code)
    }

    fn builtin_return(&mut self, args: &[Word]) -> Result<i32, Error> {
        let code = match args {
            [] => 0,
            [word] => {
                let raw = self.expand_word(word)?;
                raw.trim().parse::<i32>().map_err(|_| Error::Builtin {
                    name: "return".to_owned(),
                    message: format!("invalid return code '{raw}'"),
                })?
            }
            _ => {
                return Err(Error::Builtin {
                    name: "return".to_owned(),
                    message: format!("expected at most 1 argument, got {}", args.len()),
                });
            }
        };
        self.set_exit_code(code);
        self.exited = Some(code);
        Ok(code)
    }

    fn builtin_export(&mut self, args: &[Word]) -> Result<i32, Error> {
        self.last_subst_code.set(None);
        for word in args {
            let (key, maybe_value) = self.split_and_expand_assignment(word)?;
            if key.is_empty() || key.contains('=') {
                return Err(Error::Builtin {
                    name: "export".to_owned(),
                    message: format!("invalid variable name '{key}'"),
                });
            }
            if let Some(value) = maybe_value {
                env_insert(&mut self.env.borrow_mut(), key, value);
            }
        }
        Ok(self.last_subst_code.take().unwrap_or(0))
    }

    fn builtin_dotenv(&mut self, args: &[Word]) -> Result<i32, Error> {
        if args.is_empty() {
            return Err(Error::Builtin {
                name: "dotenv".to_owned(),
                message: "expected at least one dotenv file path".to_owned(),
            });
        }

        for word in args {
            let raw_path = self.expand_word(word)?;
            let path = self.resolve_path(&raw_path);
            let contents = std::fs::read_to_string(&path).map_err(|source| Error::Io {
                path: Some(path.clone()),
                source,
            })?;
            let document = neotales_dotenv::parse(&contents);
            if let Some((message, span)) = document.first_invalid() {
                return Err(Error::Builtin {
                    name: "dotenv".to_owned(),
                    message: format!("{}:{}: {message}", path.display(), span.line),
                });
            }
            for assignment in document.assignments() {
                let value = match assignment.quote {
                    QuoteStyle::Single | QuoteStyle::Raw => assignment.value.clone(),
                    QuoteStyle::Unquoted | QuoteStyle::Double => {
                        self.expand_text(&assignment.value)?
                    }
                };
                env_insert(&mut self.env.borrow_mut(), assignment.key.clone(), value);
            }
        }
        Ok(0)
    }

    fn builtin_unset(&mut self, args: &[Word]) -> Result<i32, Error> {
        for word in args {
            let key = self.expand_word(word)?;
            env_remove(&mut self.env.borrow_mut(), &key);
        }
        Ok(0)
    }

    fn builtin_cd(&mut self, args: &[Word]) -> Result<(i32, Vec<u8>), Error> {
        let mut print_dir = false;
        let canonical = match args {
            [] => {
                let env_ref = self.env.borrow();
                #[cfg(windows)]
                let home = env_get(&env_ref, "HOME").or_else(|| env_get(&env_ref, "USERPROFILE"));
                #[cfg(not(windows))]
                let home = env_get(&env_ref, "HOME");
                let home = home
                    .filter(|value| !value.is_empty())
                    .cloned()
                    .ok_or_else(|| Error::Builtin {
                        name: "cd".to_owned(),
                        message: "HOME not set".to_owned(),
                    })?;
                drop(env_ref);
                self.resolve_directory("cd", &home)?
            }
            [word] => {
                let target = self.expand_word(word)?;
                if target == "-" {
                    print_dir = true;
                    let previous = self
                        .old_cwd
                        .clone()
                        .or_else(|| {
                            env_get(&self.env.borrow(), "OLDPWD")
                                .filter(|value| !value.is_empty())
                                .map(PathBuf::from)
                        })
                        .ok_or_else(|| Error::Builtin {
                            name: "cd".to_owned(),
                            message: "OLDPWD not set".to_owned(),
                        })?;
                    verify_directory("cd", &previous)?
                } else {
                    self.resolve_directory("cd", &target)?
                }
            }
            _ => {
                return Err(Error::Builtin {
                    name: "cd".to_owned(),
                    message: format!("expected at most 1 directory argument, got {}", args.len()),
                });
            }
        };
        self.apply_cwd(canonical);
        let out = if print_dir {
            format!("{}\n", self.cwd.display()).into_bytes()
        } else {
            Vec::new()
        };
        Ok((0, out))
    }

    fn builtin_pwd(&self, name: &str, args: &[Word]) -> Result<(i32, Vec<u8>), Error> {
        if !args.is_empty() {
            return Err(Error::Builtin {
                name: name.to_owned(),
                message: format!("expected 0 arguments, got {}", args.len()),
            });
        }
        Ok((0, format!("{}\n", self.cwd.display()).into_bytes()))
    }

    fn builtin_pushd(&mut self, args: &[Word]) -> Result<(i32, Vec<u8>), Error> {
        match args {
            [] => {
                let Some(top) = self.dir_stack.pop() else {
                    return Err(Error::Builtin {
                        name: "pushd".to_owned(),
                        message: "directory stack empty".to_owned(),
                    });
                };
                match verify_directory("pushd", &top) {
                    Ok(canonical) => {
                        self.dir_stack.push(self.cwd.clone());
                        self.apply_cwd(canonical);
                    }
                    Err(err) => {
                        self.dir_stack.push(top);
                        return Err(err);
                    }
                }
            }
            [word] => {
                let target = self.expand_word(word)?;
                let canonical = self.resolve_directory("pushd", &target)?;
                self.dir_stack.push(self.cwd.clone());
                self.apply_cwd(canonical);
            }
            _ => {
                return Err(Error::Builtin {
                    name: "pushd".to_owned(),
                    message: format!("expected at most 1 directory argument, got {}", args.len()),
                });
            }
        }
        Ok((0, self.format_dir_stack().into_bytes()))
    }

    fn builtin_popd(&mut self, args: &[Word]) -> Result<(i32, Vec<u8>), Error> {
        if !args.is_empty() {
            return Err(Error::Builtin {
                name: "popd".to_owned(),
                message: format!("expected 0 arguments, got {}", args.len()),
            });
        }
        let Some(top) = self.dir_stack.pop() else {
            return Err(Error::Builtin {
                name: "popd".to_owned(),
                message: "directory stack empty".to_owned(),
            });
        };
        let canonical = match verify_directory("popd", &top) {
            Ok(dir) => dir,
            Err(err) => {
                self.dir_stack.push(top);
                return Err(err);
            }
        };
        self.apply_cwd(canonical);
        Ok((0, self.format_dir_stack().into_bytes()))
    }

    fn resolve_directory(&self, builtin: &str, raw_target: &str) -> Result<PathBuf, Error> {
        let resolved = self.resolve_path(raw_target);
        verify_directory(builtin, &resolved)
    }

    fn apply_cwd(&mut self, next: PathBuf) {
        let previous = std::mem::replace(&mut self.cwd, next);
        let mut env = self.env.borrow_mut();
        env_insert(
            &mut env,
            "OLDPWD".to_owned(),
            previous.to_string_lossy().into_owned(),
        );
        env_insert(
            &mut env,
            "PWD".to_owned(),
            self.cwd.to_string_lossy().into_owned(),
        );
        drop(env);
        self.old_cwd = Some(previous);
    }

    fn format_dir_stack(&self) -> String {
        let mut line = self.cwd.to_string_lossy().into_owned();
        for dir in self.dir_stack.iter().rev() {
            line.push(' ');
            line.push_str(&dir.to_string_lossy());
        }
        line.push('\n');
        line
    }

    fn split_and_expand_assignment(&self, word: &Word) -> Result<(String, Option<String>), Error> {
        for (part_index, part) in word.parts.iter().enumerate() {
            let raw = match part {
                WordPart::Literal(text) | WordPart::Expandable(text) => text,
                WordPart::CommandSubst(_) => continue,
            };
            if let Some(eq_pos) = raw.find('=') {
                let mut key_parts = word.parts[..part_index].to_vec();
                let before_eq = &raw[..eq_pos];
                if !before_eq.is_empty() {
                    key_parts.push(match part {
                        WordPart::Literal(_) => WordPart::Literal(before_eq.to_owned()),
                        WordPart::Expandable(_) => WordPart::Expandable(before_eq.to_owned()),
                        WordPart::CommandSubst(_) => unreachable!(),
                    });
                }

                let mut val_parts = Vec::new();
                let after_eq = &raw[eq_pos + 1..];
                if !after_eq.is_empty() {
                    val_parts.push(match part {
                        WordPart::Literal(_) => WordPart::Literal(after_eq.to_owned()),
                        WordPart::Expandable(_) => WordPart::Expandable(after_eq.to_owned()),
                        WordPart::CommandSubst(_) => unreachable!(),
                    });
                }
                val_parts.extend_from_slice(&word.parts[part_index + 1..]);

                let key = self.expand_word(&Word { parts: key_parts })?;
                let val = self.expand_word(&Word { parts: val_parts })?;
                return Ok((key, Some(val)));
            }
        }

        let key = self.expand_word(word)?;
        Ok((key, None))
    }

    fn expand_word(&self, word: &Word) -> Result<String, Error> {
        let mut out = String::new();
        for part in &word.parts {
            match part {
                WordPart::Literal(text) => out.push_str(text),
                WordPart::Expandable(text) => out.push_str(&self.expand_text(text)?),
                WordPart::CommandSubst(script) => {
                    self.check_depth()?;
                    let mut sub = self.fork_subshell(true, false, None, self.depth + 1);
                    let code = sub.run_script(script)?;
                    self.last_subst_code.set(Some(code));
                    let mut text = String::from_utf8_lossy(&sub.stdout).into_owned();
                    while text.ends_with('\n') {
                        text.pop();
                        if text.ends_with('\r') {
                            text.pop();
                        }
                    }
                    out.push_str(&text);
                }
            }
        }
        Ok(out)
    }

    fn expand_text(&self, text: &str) -> Result<String, Error> {
        if !text.contains('$') {
            return Ok(text.to_owned());
        }
        let reader_env = Rc::clone(&self.env);
        let writer_env = Rc::clone(&self.env);
        let mut options = ExpandOptions::new()
            .with_get(move |name| env_get(&reader_env.borrow(), name).cloned())
            .with_set(move |name, value| {
                env_insert(
                    &mut writer_env.borrow_mut(),
                    name.to_owned(),
                    value.to_owned(),
                );
                Ok(())
            });
        if !self.args.is_empty() {
            options = options.with_unix_args(
                std::iter::once("vrun".to_owned()).chain(self.args.iter().cloned()),
            );
        }
        options
            .expand(text)
            .map_err(|error| Error::Env(error.to_string()))
    }

    fn resolve_path(&self, raw: &str) -> PathBuf {
        let path = Path::new(raw);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.cwd.join(path)
        }
    }

    fn resolve_redirect_path(&self, word: &Word) -> Result<PathBuf, Error> {
        let raw = self.expand_word(word)?;
        Ok(self.resolve_path(&raw))
    }

    fn open_write_file(&self, word: &Word, append: bool) -> Result<File, Error> {
        let path = self.resolve_redirect_path(word)?;
        open_write_target(&path, append)
    }
}

struct BuiltCommand {
    command: Command,
    has_stdout_redirect: bool,
    has_stderr_redirect: bool,
}

#[derive(Default)]
struct WriterGuard(Vec<JoinHandle<()>>);

impl WriterGuard {
    fn push(&mut self, handle: JoinHandle<()>) {
        self.0.push(handle);
    }

    fn join_all(&mut self) {
        for handle in self.0.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Drop for WriterGuard {
    fn drop(&mut self) {
        self.join_all();
    }
}

struct RedirectTargets {
    stdout: Vec<(PathBuf, bool)>,
    stderr: Vec<(PathBuf, bool)>,
}

struct BlockRedirects {
    stdin_data: Option<Vec<u8>>,
    stdout_targets: Vec<(PathBuf, bool)>,
    stderr_targets: Vec<(PathBuf, bool)>,
}

fn verify_directory(builtin: &str, path: &Path) -> Result<PathBuf, Error> {
    let canonical = path.canonicalize().map_err(|source| Error::Io {
        path: Some(path.to_path_buf()),
        source,
    })?;
    if !canonical.is_dir() {
        return Err(Error::Builtin {
            name: builtin.to_owned(),
            message: format!("not a directory: {}", canonical.display()),
        });
    }
    Ok(canonical)
}

fn env_insert(map: &mut BTreeMap<String, String>, key: String, value: String) {
    #[cfg(windows)]
    env_remove(map, &key);
    map.insert(key, value);
}

fn env_remove(map: &mut BTreeMap<String, String>, key: &str) {
    #[cfg(windows)]
    {
        let existing: Vec<String> = map
            .keys()
            .filter(|candidate| candidate.eq_ignore_ascii_case(key))
            .cloned()
            .collect();
        for k in existing {
            map.remove(&k);
        }
    }
    #[cfg(not(windows))]
    {
        map.remove(key);
    }
}

pub(crate) fn env_get<'a>(map: &'a BTreeMap<String, String>, key: &str) -> Option<&'a String> {
    #[cfg(windows)]
    {
        if let Some(exact) = map.get(key) {
            return Some(exact);
        }
        map.iter()
            .find(|(candidate, _)| candidate.eq_ignore_ascii_case(key))
            .map(|(_, value)| value)
    }
    #[cfg(not(windows))]
    {
        map.get(key)
    }
}

fn append_output(dst: &mut Vec<u8>, mut src: Vec<u8>, limit: Option<usize>) {
    let Some(max) = limit else {
        if dst.is_empty() {
            *dst = src;
        } else {
            dst.extend_from_slice(&src);
        }
        return;
    };
    if dst.len() >= max {
        return;
    }
    let remaining = max - dst.len();
    if dst.is_empty() {
        if src.len() > max {
            src.truncate(max);
        }
        *dst = src;
    } else {
        let take = src.len().min(remaining);
        dst.extend_from_slice(&src[..take]);
    }
}

fn try_as_external_commands<'a>(
    stages: &'a [Node],
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Option<Vec<&'a CommandExpr>> {
    let mut exprs = Vec::with_capacity(stages.len());
    for stage in stages {
        let Node::Command(cmd) = stage else {
            return None;
        };
        if leading_assignment_count(&cmd.words) > 0 {
            return None;
        }
        let program = static_word(&cmd.words[0])?;
        if is_builtin(&program) {
            return None;
        }
        if is_fallback_builtin(&program) && resolve_in_env_path(&program, env, cwd).is_none() {
            return None;
        }
        exprs.push(cmd);
    }
    Some(exprs)
}

fn static_word(word: &Word) -> Option<String> {
    let mut out = String::new();
    for part in &word.parts {
        match part {
            WordPart::Literal(text) => out.push_str(text),
            WordPart::Expandable(text) if !text.contains('$') => out.push_str(text),
            WordPart::Expandable(_) | WordPart::CommandSubst(_) => return None,
        }
    }
    Some(out)
}

fn compare_values(left: &str, op: CompareOp, right: &str) -> bool {
    let left_trim = left.trim();
    let right_trim = right.trim();
    let ordering = match (left_trim.parse::<i128>(), right_trim.parse::<i128>()) {
        (Ok(a), Ok(b)) => a.cmp(&b),
        _ => match (left_trim.parse::<f64>(), right_trim.parse::<f64>()) {
            (Ok(a), Ok(b)) if a.is_finite() && b.is_finite() => {
                a.partial_cmp(&b).unwrap_or_else(|| left.cmp(right))
            }
            _ => left.cmp(right),
        },
    };
    match op {
        CompareOp::Eq => ordering.is_eq(),
        CompareOp::Ne => !ordering.is_eq(),
        CompareOp::Lt => ordering.is_lt(),
        CompareOp::Le => ordering.is_le(),
        CompareOp::Gt => ordering.is_gt(),
        CompareOp::Ge => ordering.is_ge(),
    }
}

fn is_assignment_word(word: &Word) -> bool {
    let Some(WordPart::Expandable(text)) = word.parts.first() else {
        return false;
    };
    let Some((name, _)) = text.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn leading_assignment_count(words: &[Word]) -> usize {
    words
        .iter()
        .take_while(|word| is_assignment_word(word))
        .count()
}

/// Maps a program that could not be started to the status POSIX shells report: `127` when the
/// program does not exist and `126` when it exists but cannot be executed.
///
/// Returns `None` for every other failure, so timeouts, output limits, wait failures, and signals
/// stay script errors.
fn unstartable_program_code(error: &neotales_exec::Error) -> Option<i32> {
    match error {
        neotales_exec::Error::NotFound { .. } => Some(127),
        neotales_exec::Error::Spawn { source, .. } => match source.kind() {
            std::io::ErrorKind::NotFound => Some(127),
            std::io::ErrorKind::PermissionDenied => Some(126),
            _ => None,
        },
        _ => None,
    }
}

fn is_builtin(program: &str) -> bool {
    matches!(
        program,
        "export"
            | "dotenv"
            | "unset"
            | "cd"
            | "pwd"
            | "cwd"
            | "pushd"
            | "popd"
            | "exit"
            | "return"
            | "true"
            | "false"
    )
}

fn open_write_target(path: &Path, append: bool) -> Result<File, Error> {
    let mut options = OpenOptions::new();
    options.write(true).create(true);
    if append {
        options.append(true);
    } else {
        options.truncate(true);
    }
    options.open(path).map_err(|source| Error::Io {
        path: Some(path.to_path_buf()),
        source,
    })
}

fn write_redirect_targets(targets: &[(PathBuf, bool)], bytes: &[u8]) -> Result<(), Error> {
    let Some((last, preceding)) = targets.split_last() else {
        return Ok(());
    };
    for (path, append) in preceding {
        let _ = open_write_target(path, *append)?;
    }
    let mut file = open_write_target(&last.0, last.1)?;
    file.write_all(bytes).map_err(|source| Error::Io {
        path: Some(last.0.clone()),
        source,
    })
}

fn pipe_bytes_to_stdio(bytes: Vec<u8>) -> Result<(Stdio, JoinHandle<()>), Error> {
    let (reader, mut writer) =
        std::io::pipe().map_err(|source| Error::Io { path: None, source })?;
    let handle = thread::Builder::new()
        .spawn(move || {
            let _ = writer.write_all(&bytes);
        })
        .map_err(|source| Error::Io { path: None, source })?;
    Ok((Stdio::from(reader), handle))
}

fn read_script_file(path: &Path) -> Result<String, Error> {
    std::fs::read_to_string(path).map_err(|source| Error::Io {
        path: Some(path.to_path_buf()),
        source,
    })
}

fn split_lines(bytes: &[u8]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            lines.push(strip_cr(&bytes[start..index]));
            start = index + 1;
        }
    }
    if start < bytes.len() {
        lines.push(strip_cr(&bytes[start..]));
    }
    lines
}

fn strip_cr(bytes: &[u8]) -> String {
    let bytes = match bytes.last() {
        Some(b'\r') => &bytes[..bytes.len() - 1],
        _ => bytes,
    };
    String::from_utf8_lossy(bytes).into_owned()
}
