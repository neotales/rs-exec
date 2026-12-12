//! PHP commands.

use std::ffi::{OsStr, OsString};
use std::sync::Once;

use neotales_exec::{Command, Executable, register_if_absent};

use crate::common;

const NAME: &str = "php";
const EXTENSIONS: [&str; 1] = [".php"];
const VARIABLE: &str = "RUN_PHP_EXE";

static REGISTER: Once = Once::new();

fn ensure_registered() {
    REGISTER.call_once(|| {
        register_if_absent(NAME, {
            let mut executable = Executable::new(NAME).variable(VARIABLE);
            executable.windows = vec![
                "${ProgramFiles}\\php\\php.exe".to_owned(),
                "${ProgramFiles(x86)}\\php\\php.exe".to_owned(),
            ];
            executable.linux = vec!["/usr/bin/php".to_owned(), "/usr/local/bin/php".to_owned()];
            executable
        });
    });
}

fn build(args: Vec<OsString>) -> Command {
    ensure_registered();
    common::command(NAME, args)
}

/// Builds `php` with `args` and no script.
pub fn new<'a>(args: impl IntoIterator<Item = &'a str>) -> Command {
    build(args.into_iter().map(OsString::from).collect())
}

/// Builds `php -f <path> -- <args>`.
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
    let mut all: Vec<OsString> = vec!["-f".into(), path.to_os_string(), "--".into()];
    all.extend(args);
    build(all)
}

/// Writes `script` to a private `.php` file and builds `php -f <file> -- <args>`.
///
/// The `--` keeps option-like operands out of the interpreter's flags. Source without an opening
/// `<?` tag gets `<?php` prepended. The command owns the file and private directory.
///
/// # Errors
///
/// Returns the I/O error when the private file cannot be written.
pub fn inline<'a>(
    script: &str,
    args: impl IntoIterator<Item = &'a str>,
) -> std::io::Result<Command> {
    let source = script.trim_start();
    let source = if source.starts_with("<?") {
        source.to_owned()
    } else {
        format!("<?php\n{source}")
    };
    let path = common::temp_file(&source, "php")?;
    let command = file_with(
        path.path().as_os_str(),
        args.into_iter().map(OsString::from).collect(),
    );
    Ok(path.attach(command))
}

/// Runs `text` as a file when it is one line ending in `.php`, and inline otherwise.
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
