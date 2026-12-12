//! zsh commands.

use std::ffi::OsString;
use std::sync::Once;

use neotales_exec::{Command, Executable, register_if_absent};

use crate::common;

const NAME: &str = "zsh";
const SCRIPT_ARGS: [&str; 4] = ["--no-rcs", "-e", "-o", "pipefail"];
const EXTENSIONS: [&str; 1] = [".zsh"];
const VARIABLE: &str = "RUN_ZSH_EXE";

static REGISTER: Once = Once::new();

fn ensure_registered() {
    REGISTER.call_once(|| {
        register_if_absent(NAME, {
            let mut executable = Executable::new(NAME).variable(VARIABLE);
            executable.windows = vec![
                "${ProgramFiles}\\Git\\usr\\bin\\zsh.exe".to_owned(),
                "${ProgramFiles}\\Git\\bin\\zsh.exe".to_owned(),
            ];
            executable.linux = vec![
                "/bin/zsh".to_owned(),
                "/usr/bin/zsh".to_owned(),
                "/usr/local/bin/zsh".to_owned(),
            ];
            executable
        });
    });
}

fn build(args: Vec<OsString>) -> Command {
    ensure_registered();
    common::command(NAME, args)
}

/// Builds `zsh` with `args` and no script.
pub fn new<'a>(args: impl IntoIterator<Item = &'a str>) -> Command {
    build(args.into_iter().map(OsString::from).collect())
}

/// Builds `zsh --no-rcs -e -o pipefail <path> <args>`.
///
/// # Errors
///
/// This constructor currently has no failure cases.
pub fn file<'a>(path: &str, args: impl IntoIterator<Item = &'a str>) -> std::io::Result<Command> {
    let normalized = common::file_path(path);
    let path = normalized.as_ref();
    file_with_shell_args(path, SCRIPT_ARGS, args)
}

/// Builds `zsh <shell_args> <path> <args>`.
///
/// `shell_args` replaces the default `--no-rcs -e -o pipefail` prefix, and an empty list means no
/// prefix; [`file()`] is the default shape.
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

/// Builds `zsh --no-rcs -e -o pipefail -c <script> zsh <args>`.
///
/// The caller's arguments follow a `$0` placeholder, so the first one reaches the script as `$1`.
///
/// # Errors
///
/// This constructor currently has no failure cases.
pub fn inline<'a>(
    script: &str,
    args: impl IntoIterator<Item = &'a str>,
) -> std::io::Result<Command> {
    inline_with_shell_args(script, SCRIPT_ARGS, args)
}

/// Builds `zsh <shell_args> -c <script> zsh <args>`.
///
/// `shell_args` replaces the default `--no-rcs -e -o pipefail` prefix, and an empty list means no
/// prefix; [`inline()`] is the default shape. The caller's arguments follow a `$0` placeholder, so
/// the first one reaches the script as `$1`.
///
/// # Errors
///
/// This constructor currently has no failure cases.
pub fn inline_with_shell_args<'a, S, A>(
    script: &str,
    shell_args: S,
    args: A,
) -> std::io::Result<Command>
where
    S: IntoIterator<Item = &'a str>,
    A: IntoIterator<Item = &'a str>,
{
    let mut all: Vec<OsString> = shell_args.into_iter().map(OsString::from).collect();
    all.push("-c".into());
    all.push(script.into());
    // `-c` makes the next word `$0`, so a placeholder keeps the first caller argument at `$1`.
    all.push(NAME.into());
    all.extend(args.into_iter().map(OsString::from));
    Ok(build(all))
}

/// Runs `text` as a file when it is one line ending in `.zsh`, and inline otherwise.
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
