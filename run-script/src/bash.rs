//! Bash commands.

use std::ffi::OsString;
use std::sync::Once;

use neotales_exec::{Command, Executable, register_if_absent};

use crate::common;

const NAME: &str = "bash";
const SCRIPT_ARGS: [&str; 4] = ["--noprofile", "--norc", "-eo", "pipefail"];

#[cfg(windows)]
const VARIABLE: &str = "RUN_WIN_BASH_EXE";
#[cfg(not(windows))]
const VARIABLE: &str = "RUN_BASH_EXE";

static REGISTER: Once = Once::new();

fn ensure_registered() {
    REGISTER.call_once(|| {
        register_if_absent(NAME, {
            let mut executable = Executable::new(NAME).variable(VARIABLE);
            executable.windows = vec![
                "${ProgramFiles}\\Git\\bin\\bash.exe".to_owned(),
                "%ProgramFiles(x86)%\\Git\\bin\\bash.exe".to_owned(),
                "${SystemRoot}\\System32\\bash.exe".to_owned(),
            ];
            executable.linux = vec!["/bin/bash".to_owned(), "/usr/bin/bash".to_owned()];
            executable
        });
    });
}

fn build(args: impl IntoIterator<Item = OsString>) -> Command {
    ensure_registered();
    common::command(NAME, args)
}

/// Builds `bash` with `args` and no script.
pub fn new<'a>(args: impl IntoIterator<Item = &'a str>) -> Command {
    build(args.into_iter().map(OsString::from))
}

/// Builds `bash --noprofile --norc -eo pipefail <path> <args>`.
///
/// # Errors
///
/// Returns an I/O error if a WSL path cannot be resolved.
pub fn file<'a>(path: &str, args: impl IntoIterator<Item = &'a str>) -> std::io::Result<Command> {
    file_with_shell_args(path, SCRIPT_ARGS, args)
}

/// Builds `bash <shell_args> <path> <args>`.
///
/// `shell_args` replaces the default `--noprofile --norc -eo pipefail` prefix, and an empty list
/// means no prefix; [`file()`] is the default shape.
///
/// # Errors
///
/// Returns an I/O error if a WSL path cannot be resolved.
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
    ensure_registered();
    let command = common::command(NAME, []);
    let path = resolve_script_file(path, command.get_program())?;
    Ok(command.args_owned(
        shell_args
            .into_iter()
            .map(OsString::from)
            .chain([OsString::from(path.as_ref())])
            .chain(args.into_iter().map(OsString::from)),
    ))
}

/// Builds `bash --noprofile --norc -eo pipefail -c <script> bash <args>`.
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

/// Builds `bash <shell_args> -c <script> bash <args>`.
///
/// `shell_args` replaces the default `--noprofile --norc -eo pipefail` prefix, and an empty list
/// means no prefix; [`inline()`] is the default shape.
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
    // `-c` makes the next word `$0`, so a placeholder keeps the first caller argument at `$1`.
    Ok(build(
        shell_args
            .into_iter()
            .map(OsString::from)
            .chain(["-c", script, NAME].map(OsString::from))
            .chain(args.into_iter().map(OsString::from)),
    ))
}

/// Runs `text` as a file when it is one line ending in `.sh`, and inline otherwise.
///
/// # Errors
///
/// Returns an I/O error if a WSL file path cannot be resolved.
pub fn script<'a>(text: &str, args: impl IntoIterator<Item = &'a str>) -> std::io::Result<Command> {
    match common::script_file(text, &[".sh"]) {
        Some(path) => file(path, args),
        None => inline(text, args),
    }
}

/// Rewrites a path for the built-in WSL launcher and its default drive mounts.
#[cfg(windows)]
fn resolve_script_file<'a>(
    path: &'a str,
    program: &std::ffi::OsStr,
) -> std::io::Result<std::borrow::Cow<'a, str>> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Path, Prefix};

    let system_bash = std::env::var_os("SystemRoot")
        .map(|root| Path::new(&root).join("System32").join("bash.exe"));
    let is_wsl = system_bash.as_ref().is_some_and(|expected| {
        expected
            .as_os_str()
            .encode_wide()
            .map(windows_path_unit)
            .eq(program.encode_wide().map(windows_path_unit))
    });
    if !is_wsl {
        return Ok(std::borrow::Cow::Borrowed(path));
    }

    let path = Path::new(path);
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else if path.has_root() || matches!(path.components().next(), Some(Component::Prefix(_))) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "ambiguous WSL file path",
        ));
    } else {
        std::env::current_dir()?.join(path)
    };

    let mut parts = absolute.components();
    if let Some(Component::Prefix(prefix)) = parts.next()
        && let Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) = prefix.kind()
    {
        let tail = parts
            .as_path()
            .to_str()
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "WSL file path is not Unicode",
                )
            })?
            .replace('\\', "/");
        let drive = char::from(drive.to_ascii_lowercase());
        return Ok(std::borrow::Cow::Owned(format!("/mnt/{drive}{tail}")));
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "WSL file path must use a local drive",
    ))
}

/// Folds Windows drive path separators and ASCII case for the built-in launcher comparison.
#[cfg(windows)]
fn windows_path_unit(unit: u16) -> u16 {
    const CASE_BIT: u16 = 0x20;

    if unit == u16::from(b'/') {
        u16::from(b'\\')
    } else if (u16::from(b'A')..=u16::from(b'Z')).contains(&unit) {
        unit | CASE_BIT
    } else {
        unit
    }
}

#[cfg(not(windows))]
// The Windows implementation can fail while resolving a WSL path.
#[allow(clippy::unnecessary_wraps)]
fn resolve_script_file<'a>(
    path: &'a str,
    _program: &std::ffi::OsStr,
) -> std::io::Result<std::borrow::Cow<'a, str>> {
    Ok(std::borrow::Cow::Borrowed(path))
}
