//! Julia commands.

use std::ffi::OsString;
use std::sync::Once;

use neotales_exec::{Command, Executable, register_if_absent};

use crate::common;

const NAME: &str = "julia";
const EXTENSIONS: [&str; 1] = [".jl"];
const VARIABLE: &str = "RUN_JULIA_EXE";

static REGISTER: Once = Once::new();

fn ensure_registered() {
    REGISTER.call_once(|| {
        register_if_absent(NAME, {
            let mut executable = Executable::new(NAME).variable(VARIABLE);
            executable.windows = vec![
                "${LOCALAPPDATA}\\Programs\\Julia\\bin\\julia.exe".to_owned(),
                "${ProgramFiles}\\Julia\\bin\\julia.exe".to_owned(),
            ];
            executable.linux = vec![
                "/usr/bin/julia".to_owned(),
                "/usr/local/bin/julia".to_owned(),
                "${HOME}/.juliaup/bin/julia".to_owned(),
            ];
            executable
        });
    });
}

fn build(args: Vec<OsString>) -> Command {
    ensure_registered();
    common::command(NAME, args)
}

/// Builds `julia` with `args` and no script.
pub fn new<'a>(args: impl IntoIterator<Item = &'a str>) -> Command {
    build(args.into_iter().map(OsString::from).collect())
}

/// Builds `julia <path> <args>`.
///
/// # Errors
///
/// This constructor currently has no failure cases.
pub fn file<'a>(path: &str, args: impl IntoIterator<Item = &'a str>) -> std::io::Result<Command> {
    let normalized = common::file_path(path);
    let path = normalized.as_ref();
    let mut all: Vec<OsString> = vec![path.into()];
    all.extend(args.into_iter().map(OsString::from));
    Ok(build(all))
}

/// Builds `julia -e <script> -- <args>`.
///
/// `--` is always passed, so a caller argument that looks like a Julia flag reaches `ARGS`.
///
/// # Errors
///
/// This constructor currently has no failure cases.
pub fn inline<'a>(
    script: &str,
    args: impl IntoIterator<Item = &'a str>,
) -> std::io::Result<Command> {
    let mut all: Vec<OsString> = vec!["-e".into(), script.into(), "--".into()];
    all.extend(args.into_iter().map(OsString::from));
    Ok(build(all))
}

/// Runs `text` as a file when it is one line ending in `.jl`, and inline otherwise.
///
/// # Errors
///
/// This constructor currently has no failure cases.
pub fn script<'a>(text: &str, args: impl IntoIterator<Item = &'a str>) -> std::io::Result<Command> {
    match common::script_file(text, &EXTENSIONS) {
        Some(path) => file(path, args),
        None => inline(text, args),
    }
}
