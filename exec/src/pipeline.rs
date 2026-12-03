//! Pipelines: several processes with each stage's stdout wired to the next stage's stdin.

use std::io::{self, Read};
use std::process::{Child, ChildStdout, Command as ProcessCommand, ExitStatus, Stdio};
use std::thread::{self, JoinHandle};
use std::time::SystemTime;

use crate::command::Command;
use crate::error::Error;
use crate::output::{Output, Stage};

/// Several commands run at once, each stage's stdout handed to the next stage's stdin.
///
/// Every stage is started before the first one is waited for, so a full pipe buffer cannot
/// deadlock the chain. A three-stage pipeline is the same shape as a two-stage one; nothing
/// special-cases the first and last stage beyond where stdin and stdout go.
#[derive(Debug)]
pub struct Pipeline {
    stages: Vec<Command>,
    max_output_bytes: Option<usize>,
}

impl Pipeline {
    pub(crate) fn new(stages: Vec<Command>) -> Self {
        let max_output_bytes = stages.iter().filter_map(Command::output_limit).min();
        Self {
            stages,
            max_output_bytes,
        }
    }

    /// Appends a stage whose stdin is the previous stage's stdout.
    #[must_use]
    pub fn pipe(mut self, next: Command) -> Self {
        self.max_output_bytes = merge_limit(self.max_output_bytes, next.output_limit());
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
    /// Excess bytes continue to be drained and discarded so child processes cannot deadlock on full
    /// pipes.
    #[must_use]
    pub const fn max_output_bytes(mut self, limit: usize) -> Self {
        self.max_output_bytes = Some(limit);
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
    /// waited for first. Returns [`Error::Wait`] when a status cannot be collected, and
    /// [`Error::Terminated`] only when the last stage was killed by a signal.
    pub fn output(self) -> Result<Output, Error> {
        execute(self.stages, Mode::Capture, self.max_output_bytes)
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
    /// waited for first. Returns [`Error::Wait`] when a status cannot be collected, and
    /// [`Error::Terminated`] only when the last stage was killed by a signal.
    pub fn exec(self) -> Result<Output, Error> {
        execute(self.stages, Mode::Exec, self.max_output_bytes)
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
    /// waited for first. Returns [`Error::Wait`] when a status cannot be collected, and
    /// [`Error::Terminated`] only when the last stage was killed by a signal.
    pub fn run(self) -> Result<Output, Error> {
        execute(self.stages, Mode::Inherit, self.max_output_bytes)
    }
}

const fn merge_limit(left: Option<usize>, right: Option<usize>) -> Option<usize> {
    match (left, right) {
        (Some(a), Some(b)) => Some(if a < b { a } else { b }),
        (Some(a), None) => Some(a),
        (None, b) => b,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Capture,
    Inherit,
    Exec,
}

fn execute(
    mut stages: Vec<Command>,
    mode: Mode,
    max_output_bytes: Option<usize>,
) -> Result<Output, Error> {
    let started_at = SystemTime::now();
    let last_index = stages.len().saturating_sub(1);

    let mut children: Vec<Child> = Vec::with_capacity(stages.len());
    let mut stderr_readers: Vec<Option<JoinHandle<Vec<u8>>>> = Vec::with_capacity(stages.len());
    let mut stdout_reader: Option<JoinHandle<Vec<u8>>> = None;
    let mut stdin_of_next: Option<ChildStdout> = None;

    for (index, stage) in stages.iter_mut().enumerate() {
        stage.fire_hooks();
        let is_first = index == 0;
        let is_last = index == last_index;
        let mut command =
            configure_stage_command(stage, stdin_of_next.take(), is_first, is_last, mode);

        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(source) => {
                stop(&mut children, &mut stderr_readers, &mut stdout_reader);
                return Err(Error::Spawn {
                    program: stage.get_program().to_os_string(),
                    source,
                });
            }
        };

        let child_stderr = child.stderr.take();
        let child_stdout = child.stdout.take();
        children.push(child);

        let stderr_handle = match child_stderr {
            Some(stderr) => match spawn_reader(stderr, max_output_bytes) {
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
                match spawn_reader(stdout, max_output_bytes) {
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

    let (codes, wait_error) = wait(&mut children, &stages);
    let mut stage_stderr: Vec<Vec<u8>> = stderr_readers
        .into_iter()
        .map(|reader| reader.map_or_default(finish))
        .collect();
    let mut last_stdout = stdout_reader.map_or_default(finish);

    if let Some(error) = wait_error {
        return Err(error);
    }

    let stage_outputs = build_stage_outputs(&stages, &codes, &mut stage_stderr, &mut last_stdout);

    let last = &stage_outputs[last_index];
    Ok(Output {
        stdout: last.stdout.clone(),
        stderr: last.stderr.clone(),
        code: last.code,
        program: last.program.clone(),
        args: last.args.clone(),
        started_at,
        ended_at: SystemTime::now(),
        stages: stage_outputs,
    })
}

fn build_stage_outputs(
    stages: &[Command],
    codes: &[i32],
    stage_stderr: &mut [Vec<u8>],
    last_stdout: &mut Vec<u8>,
) -> Vec<Stage> {
    let last_index = stages.len().saturating_sub(1);
    let mut stage_outputs = Vec::with_capacity(stages.len());
    for (index, stage) in stages.iter().enumerate() {
        stage_outputs.push(Stage {
            program: stage.get_program().to_os_string(),
            args: stage.arguments_slice().to_vec(),
            code: codes.get(index).copied().unwrap_or_default(),
            stdout: if index == last_index {
                std::mem::take(last_stdout)
            } else {
                Vec::new()
            },
            stderr: stage_stderr.get_mut(index).map_or_default(std::mem::take),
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

fn wait(children: &mut [Child], stages: &[Command]) -> (Vec<i32>, Option<Error>) {
    let last_index = stages.len().saturating_sub(1);
    let mut codes = Vec::with_capacity(children.len());
    let mut error = None;

    for (index, (child, stage)) in children.iter_mut().zip(stages).enumerate() {
        match child.wait() {
            Ok(status) => {
                let terminated = status.code().is_none();
                codes.push(exit_code(status));
                if index == last_index && terminated && error.is_none() {
                    error = Some(Error::Terminated {
                        program: stage.get_program().to_os_string(),
                    });
                }
            }
            Err(source) => {
                codes.push(0);
                if error.is_none() {
                    error = Some(Error::Wait {
                        program: stage.get_program().to_os_string(),
                        source,
                    });
                }
            }
        }
    }

    (codes, error)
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
    children: &mut [Child],
    stderr_readers: &mut Vec<Option<JoinHandle<Vec<u8>>>>,
    stdout_reader: &mut Option<JoinHandle<Vec<u8>>>,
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
) -> io::Result<JoinHandle<Vec<u8>>> {
    thread::Builder::new().spawn(move || {
        let mut buffer = Vec::new();
        match limit {
            None => {
                let _ = reader.read_to_end(&mut buffer);
            }
            Some(max) => {
                let mut chunk = [0_u8; 8192];
                loop {
                    match reader.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if buffer.len() < max {
                                let keep = n.min(max - buffer.len());
                                buffer.extend_from_slice(&chunk[..keep]);
                            }
                        }
                    }
                }
            }
        }
        buffer
    })
}

fn finish(reader: JoinHandle<Vec<u8>>) -> Vec<u8> {
    reader.join().unwrap_or_default()
}
