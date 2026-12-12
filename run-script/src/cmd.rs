//! Windows `cmd` commands.
//!
//! There is no `cmd` runtime in the reference implementation; this module adds it with the same
//! shape as the others. On a system without `cmd`, [`new`] resolves to the bare name and the spawn
//! reports the missing program.

use std::ffi::OsString;
use std::sync::Once;

use neotales_exec::{Command, Executable, register_if_absent};

use crate::common;

const NAME: &str = "cmd";
const SCRIPT_ARGS: [&str; 2] = ["/d", "/c"];
const EXTENSIONS: [&str; 2] = [".bat", ".cmd"];
const VARIABLE: &str = "COMSPEC";

static REGISTER: Once = Once::new();

fn ensure_registered() {
    REGISTER.call_once(|| {
        register_if_absent(NAME, {
            let mut executable = Executable::new(NAME).variable(VARIABLE);
            executable.windows = vec!["${SystemRoot}\\System32\\cmd.exe".to_owned()];
            executable
        });
    });
}

fn build(args: Vec<OsString>) -> Command {
    ensure_registered();
    common::command(NAME, args)
}

/// Builds `cmd` with `args` and no script.
pub fn new<'a>(args: impl IntoIterator<Item = &'a str>) -> Command {
    build(args.into_iter().map(OsString::from).collect())
}

/// Builds `cmd /d /c <path>` for a batch file.
///
/// # Errors
///
/// Returns `InvalidInput` for unsupported arguments, paths, or multiline command text.
pub fn file<'a>(path: &str, args: impl IntoIterator<Item = &'a str>) -> std::io::Result<Command> {
    file_with_shell_args(path, SCRIPT_ARGS, args)
}

/// Builds `cmd <shell_args> <path>` for a batch file.
///
/// `shell_args` replaces the default `/d /c` prefix, and an empty list means no prefix; [`file()`] is
/// the default shape. Replacing the prefix also drops `/c`, so pass `/c` back unless the caller
/// wants something else.
///
/// # Errors
///
/// Returns `InvalidInput` for unsupported arguments, paths, or multiline command text.
pub fn file_with_shell_args<'a, S, A>(
    path: &str,
    shell_args: S,
    args: A,
) -> std::io::Result<Command>
where
    S: IntoIterator<Item = &'a str>,
    A: IntoIterator<Item = &'a str>,
{
    let normalized = common::file_path(path);
    let path = normalized.as_ref();
    let mut all: Vec<OsString> = shell_args.into_iter().map(OsString::from).collect();
    let extension = std::path::Path::new(path)
        .extension()
        .and_then(std::ffi::OsStr::to_str);
    if !extension
        .is_some_and(|ext| ext.eq_ignore_ascii_case("bat") || ext.eq_ignore_ascii_case("cmd"))
        || !path.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'\\' | b'/' | b':')
        })
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "cmd file path contains unsupported characters",
        ));
    }
    if args.into_iter().next().is_some() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "cmd does not support script arguments",
        ));
    }
    all.push(path.into());
    Ok(build(all))
}

/// Builds `cmd /d /c <script>` from trusted command text.
///
/// # Errors
///
/// Returns `InvalidInput` for unsupported arguments, paths, or multiline command text.
pub fn inline<'a>(
    script: &str,
    args: impl IntoIterator<Item = &'a str>,
) -> std::io::Result<Command> {
    inline_with_shell_args(script, SCRIPT_ARGS, args)
}

/// Builds `cmd <shell_args> <script>` from trusted command text.
/// Arguments are rejected because `cmd` does not preserve ordinary argv quoting.
///
/// `shell_args` replaces the default `/d /c` prefix, and an empty list means no prefix; [`inline()`]
/// is the default shape. Replacing the prefix also drops `/c`, so pass `/c` back unless the caller
/// wants something else.
///
/// # Errors
///
/// Returns `InvalidInput` for unsupported arguments, paths, or multiline command text.
pub fn inline_with_shell_args<'a, S, A>(
    script: &str,
    shell_args: S,
    args: A,
) -> std::io::Result<Command>
where
    S: IntoIterator<Item = &'a str>,
    A: IntoIterator<Item = &'a str>,
{
    if args.into_iter().next().is_some() || script.is_empty() || script.contains(['\r', '\n', '\0'])
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "cmd arguments or multiline source are unsupported",
        ));
    }
    let command = new(shell_args);
    #[cfg(windows)]
    let command = command.raw_arg(script);
    #[cfg(not(windows))]
    let command = command.arg(script);
    Ok(command)
}

/// Runs `text` as a file when it is one line ending in `.bat` or `.cmd`, and inline otherwise.
///
/// # Errors
///
/// Returns `InvalidInput` for unsupported arguments, paths, or multiline command text.
pub fn script<'a>(text: &str, args: impl IntoIterator<Item = &'a str>) -> std::io::Result<Command> {
    match common::script_file(text, &EXTENSIONS) {
        Some(path) => file(path, args),
        None => inline(text, args),
    }
}
