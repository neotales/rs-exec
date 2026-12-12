//! uv commands.

use std::ffi::{OsStr, OsString};
use std::sync::Once;

use neotales_exec::{Command, Executable, register_if_absent};

use crate::common;

const NAME: &str = "uv";
const EXTENSIONS: [&str; 1] = [".py"];
const VARIABLE: &str = "RUN_UV_EXE";

static REGISTER: Once = Once::new();

fn ensure_registered() {
    REGISTER.call_once(|| {
        register_if_absent(NAME, {
            let mut executable = Executable::new(NAME).variable(VARIABLE);
            executable.windows = vec![
                "${USERPROFILE}\\.local\\bin\\uv.exe".to_owned(),
                "${LOCALAPPDATA}\\uv\\uv.exe".to_owned(),
            ];
            executable.linux = vec![
                "${HOME}/.local/bin/uv".to_owned(),
                "${HOME}/.cargo/bin/uv".to_owned(),
                "/usr/local/bin/uv".to_owned(),
                "/usr/bin/uv".to_owned(),
            ];
            executable
        });
    });
}

fn build(args: Vec<OsString>) -> Command {
    ensure_registered();
    common::command(NAME, args)
}

/// Builds `uv` with `args` and no script.
pub fn new<'a>(args: impl IntoIterator<Item = &'a str>) -> Command {
    build(args.into_iter().map(OsString::from).collect())
}

/// Builds `uv run <path> <args>`.
///
/// # Errors
///
/// This constructor currently has no failure cases.
pub fn file<'a>(path: &str, args: impl IntoIterator<Item = &'a str>) -> std::io::Result<Command> {
    let normalized = common::file_path(path);
    let path = normalized.as_ref();
    Ok(file_with(
        OsStr::new(path),
        args.into_iter().map(OsString::from).collect(),
    ))
}

fn file_with(path: &OsStr, args: Vec<OsString>) -> Command {
    let mut all: Vec<OsString> = vec!["run".into(), path.to_os_string()];
    all.extend(args);
    build(all)
}

/// Writes `script` to a private `.py` file and builds `uv run <file> <args>`.
///
/// A PEP 723 header needs a file that uv can read, so the source is materialised before the run.
/// The command owns the file and private directory; [`Command::temp_file`] exposes the path.
///
/// # Errors
///
/// Returns the I/O error when the private file cannot be written.
pub fn inline<'a>(
    script: &str,
    args: impl IntoIterator<Item = &'a str>,
) -> std::io::Result<Command> {
    let path = common::temp_file(script, "py")?;
    let command = file_with(
        path.path().as_os_str(),
        args.into_iter().map(OsString::from).collect(),
    );
    Ok(path.attach(command))
}

/// Runs `text` as a file when it is one line ending in `.py`, and inline otherwise.
///
/// # Errors
///
/// Returns the I/O error from [`inline()`] when the source has to be written.
pub fn script<'a>(text: &str, args: impl IntoIterator<Item = &'a str>) -> std::io::Result<Command> {
    match common::script_file(text, &EXTENSIONS) {
        Some(path) => file(path, args),
        None => inline(text, args),
    }
}
