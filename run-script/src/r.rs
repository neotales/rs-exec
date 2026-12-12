//! R commands.
//!
//! The module is `r`; the executable it runs is `Rscript`.

use std::ffi::{OsStr, OsString};
use std::sync::Once;

use neotales_exec::{Command, Executable, register_if_absent};

use crate::common;

const NAME: &str = "Rscript";
const EXTENSIONS: [&str; 2] = [".R", ".r"];
const VARIABLE: &str = "RUN_RSCRIPT_EXE";

static REGISTER: Once = Once::new();

fn ensure_registered() {
    REGISTER.call_once(|| {
        register_if_absent(NAME, {
            let mut executable = Executable::new(NAME).variable(VARIABLE);
            executable.windows = vec!["${ProgramFiles}\\R\\bin\\Rscript.exe".to_owned()];
            executable.linux = vec![
                "/usr/bin/Rscript".to_owned(),
                "/usr/local/bin/Rscript".to_owned(),
            ];
            executable
        });
    });
}

fn build(args: Vec<OsString>) -> Command {
    ensure_registered();
    common::command(NAME, args)
}

/// Builds `Rscript` with `args` and no script.
pub fn new<'a>(args: impl IntoIterator<Item = &'a str>) -> Command {
    build(args.into_iter().map(OsString::from).collect())
}

/// Builds `Rscript <path> <args>`.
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
    let mut all: Vec<OsString> = vec![path.to_os_string()];
    all.extend(args);
    build(all)
}

/// Writes `script` to a private `.R` file and builds `Rscript <file> <args>`.
///
/// This uses the same argument handling as [`file()`], so the source is materialised
/// and run as a file. The command owns the file and private directory; [`Command::temp_file`] exposes the path.
///
/// # Errors
///
/// Returns the I/O error when the private file cannot be written.
pub fn inline<'a>(
    script: &str,
    args: impl IntoIterator<Item = &'a str>,
) -> std::io::Result<Command> {
    let path = common::temp_file(script, "R")?;
    let command = file_with(
        path.path().as_os_str(),
        args.into_iter().map(OsString::from).collect(),
    );
    Ok(path.attach(command))
}

/// Runs `text` as a file when it is one line ending in `.R` or `.r`, and inline otherwise.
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
