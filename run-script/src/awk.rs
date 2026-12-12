//! awk commands.

use std::ffi::OsString;
use std::sync::Once;

use neotales_exec::{Command, Executable, register_if_absent};

use crate::common;

const NAME: &str = "awk";
const EXTENSIONS: [&str; 1] = [".awk"];
const VARIABLE: &str = "RUN_AWK_EXE";

static REGISTER: Once = Once::new();

fn ensure_registered() {
    REGISTER.call_once(|| {
        register_if_absent(NAME, {
            let mut executable = Executable::new(NAME).variable(VARIABLE);
            executable.windows = vec!["${ProgramFiles}\\Git\\usr\\bin\\awk.exe".to_owned()];
            executable.linux = vec![
                "/usr/bin/awk".to_owned(),
                "/usr/bin/gawk".to_owned(),
                "/bin/awk".to_owned(),
            ];
            executable
        });
    });
}

fn build(args: Vec<OsString>) -> Command {
    ensure_registered();
    common::command(NAME, args)
}

/// Builds `awk` with `args` and no script.
pub fn new<'a>(args: impl IntoIterator<Item = &'a str>) -> Command {
    build(args.into_iter().map(OsString::from).collect())
}

/// Builds `awk -f <path> -- <operands>`.
///
/// # Errors
///
/// This constructor currently has no failure cases.
pub fn file<'a>(path: &str, args: impl IntoIterator<Item = &'a str>) -> std::io::Result<Command> {
    let normalized = common::file_path(path);
    let path = normalized.as_ref();
    let mut all: Vec<OsString> = vec!["-f".into(), path.into(), "--".into()];
    all.extend(args.into_iter().map(OsString::from));
    Ok(build(all))
}

/// Builds `awk -- <script> <operands>`.
///
/// The remaining operands are awk input files or variable assignments, not opaque script parameters.
///
/// # Errors
///
/// This constructor currently has no failure cases.
pub fn inline<'a>(
    script: &str,
    args: impl IntoIterator<Item = &'a str>,
) -> std::io::Result<Command> {
    let mut all: Vec<OsString> = vec!["--".into(), script.into()];
    all.extend(args.into_iter().map(OsString::from));
    Ok(build(all))
}

/// Runs `text` as a file when it is one line ending in `.awk`, and inline otherwise.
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
