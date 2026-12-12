//! Bun commands.

use std::ffi::OsString;
use std::sync::Once;

use neotales_exec::{Command, Executable, register_if_absent};

use crate::common;

const NAME: &str = "bun";
const EXTENSIONS: [&str; 4] = [".js", ".mjs", ".cjs", ".ts"];

#[cfg(windows)]
const VARIABLE: &str = "RUN_WIN_BUN_EXE";
#[cfg(not(windows))]
const VARIABLE: &str = "RUN_BUN_EXE";

static REGISTER: Once = Once::new();

fn ensure_registered() {
    REGISTER.call_once(|| {
        register_if_absent(NAME, {
            let mut executable = Executable::new(NAME).variable(VARIABLE);
            executable.windows = vec![
                "${USERPROFILE}\\.bun\\bin\\bun.exe".to_owned(),
                "${LOCALAPPDATA}\\Programs\\bin\\bun.exe".to_owned(),
                "${LOCALAPPDATA}\\Microsoft\\WinGet\\Links\\bin.exe".to_owned(),
                "${ProgramFiles}\\bun\\bin\\bun.exe".to_owned(),
                "${ProgramFiles(x86)}\\bun\\bin\\bun.exe".to_owned(),
            ];
            executable.linux = vec![
                "${HOME}/.bun/bin/bun".to_owned(),
                "${HOME}/.local/bin/bun".to_owned(),
                "/usr/bin/bun".to_owned(),
                "/usr/local/bin/bun".to_owned(),
            ];
            executable
        });
    });
}

fn build(args: Vec<OsString>) -> Command {
    ensure_registered();
    common::command(NAME, args)
}

/// Builds `bun` with `args` and no script.
pub fn new<'a>(args: impl IntoIterator<Item = &'a str>) -> Command {
    build(args.into_iter().map(OsString::from).collect())
}

/// Builds `bun <path> <args>`.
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

/// Builds `bun -e <script> <args>`.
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

/// Runs `text` as a file when it is one line ending in a JavaScript extension, and inline
/// otherwise.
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
