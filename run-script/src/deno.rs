//! Deno commands.

use std::ffi::OsString;
use std::sync::Once;

use neotales_exec::{Command, Executable, register_if_absent};

use crate::common;

const NAME: &str = "deno";
const FILE_ARGS: [&str; 1] = ["run"];
const EXTENSIONS: [&str; 4] = [".js", ".mjs", ".cjs", ".ts"];
const VARIABLE: &str = "RUN_DENO_EXE";

static REGISTER: Once = Once::new();

fn ensure_registered() {
    REGISTER.call_once(|| {
        register_if_absent(NAME, {
            let mut executable = Executable::new(NAME).variable(VARIABLE);
            executable.windows = vec![
                "C:\\Program Files\\deno\\deno.exe".to_owned(),
                "${USERPROFILE}\\.deno\\bin\\deno.exe".to_owned(),
            ];
            executable.linux = vec![
                "/usr/bin/deno".to_owned(),
                "/usr/local/bin/deno".to_owned(),
                "${HOME}/.deno/bin/deno".to_owned(),
            ];
            executable
        });
    });
}

fn build(args: Vec<OsString>) -> Command {
    ensure_registered();
    common::command(NAME, args)
}

/// Builds `deno` with `args` and no script.
pub fn new<'a>(args: impl IntoIterator<Item = &'a str>) -> Command {
    build(args.into_iter().map(OsString::from).collect())
}

/// Builds `deno run <path> <args>` without granting all permissions.
/// Use [`file_with_shell_args`] with `["run", "-A"]` to opt in to all permissions.
///
/// # Errors
///
/// This constructor currently has no failure cases.
pub fn file<'a>(path: &str, args: impl IntoIterator<Item = &'a str>) -> std::io::Result<Command> {
    let normalized = common::file_path(path);
    let path = normalized.as_ref();
    file_with_shell_args(path, FILE_ARGS, args)
}

/// Builds `deno <shell_args> <path> <args>`.
///
/// `shell_args` replaces the default `run` prefix, and an empty list means no prefix; [`file()`]
/// is the default shape.
///
/// # Errors
///
/// This constructor currently has no failure cases.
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
    all.push(path.into());
    all.extend(args.into_iter().map(OsString::from));
    Ok(build(all))
}

/// Writes source to a private file and runs it without granting all permissions.
///
/// # Errors
///
/// Returns an I/O error if the private source file cannot be created or written.
pub fn inline<'a>(
    script: &str,
    args: impl IntoIterator<Item = &'a str>,
) -> std::io::Result<Command> {
    inline_with_shell_args(script, FILE_ARGS, args)
}

/// Builds `deno <shell_args> <private source file> <args>`.
///
/// `shell_args` replaces the default `run` prefix. Use `["run", "-A"]` to grant all permissions.
///
/// # Errors
///
/// Returns an I/O error if the private source file cannot be created or written.
pub fn inline_with_shell_args<'a, S, A>(
    script: &str,
    shell_args: S,
    args: A,
) -> std::io::Result<Command>
where
    S: IntoIterator<Item = &'a str>,
    A: IntoIterator<Item = &'a str>,
{
    let path = common::temp_file(script, "ts")?;
    let mut all: Vec<OsString> = shell_args.into_iter().map(OsString::from).collect();
    all.push(path.path().as_os_str().to_owned());
    all.extend(args.into_iter().map(OsString::from));
    Ok(path.attach(build(all)))
}

/// Runs `text` as a file when it is one line ending in a JavaScript extension, and inline
/// otherwise.
///
/// # Errors
///
/// Returns an I/O error if the private source file cannot be created or written.
pub fn script<'a>(text: &str, args: impl IntoIterator<Item = &'a str>) -> std::io::Result<Command> {
    match common::script_file(text, &EXTENSIONS) {
        Some(path) => file(path, args),
        None => inline(text, args),
    }
}
