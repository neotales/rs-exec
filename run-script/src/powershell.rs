//! Windows PowerShell commands.

use std::ffi::OsString;
use std::sync::Once;

use neotales_exec::{Command, Executable, register_if_absent};

use crate::common;

const NAME: &str = "powershell";
const SCRIPT_ARGS: [&str; 2] = ["-NoLogo", "-NoProfile"];
const BYPASS_ARGS: [&str; 4] = ["-NoLogo", "-NoProfile", "-ExecutionPolicy", "Bypass"];
const VARIABLE: &str = "POWERSHELL_EXE";

static REGISTER: Once = Once::new();

fn ensure_registered() {
    REGISTER.call_once(|| {
        register_if_absent(NAME, {
            let mut executable = Executable::new(NAME).variable(VARIABLE);
            executable.windows =
                vec!["${SystemRoot}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe".to_owned()];
            executable.linux = vec!["/bin/pwsh".to_owned(), "/usr/bin/pwsh".to_owned()];
            executable
        });
    });
}

fn build(args: Vec<OsString>) -> Command {
    ensure_registered();
    common::command(NAME, args)
}

/// Builds `powershell` with `args` and no script.
pub fn new<'a>(args: impl IntoIterator<Item = &'a str>) -> Command {
    build(args.into_iter().map(OsString::from).collect())
}

/// Builds `powershell -NoLogo -NoProfile -File <path> <args>`.
///
/// Use [`file_bypass`] to opt in to execution policy bypass.
///
/// # Errors
///
/// This constructor currently has no failure cases.
pub fn file<'a>(path: &str, args: impl IntoIterator<Item = &'a str>) -> std::io::Result<Command> {
    let normalized = common::file_path(path);
    let path = normalized.as_ref();
    file_with_shell_args(path, SCRIPT_ARGS, args)
}

/// Builds `powershell -NoLogo -NoProfile -ExecutionPolicy Bypass -File <path> <args>`.
///
/// This is the explicit opt-in counterpart to [`file()`]; the default helpers do not
/// bypass the execution policy. Values after the path are subject to PowerShell
/// script parameter binding.
///
/// # Errors
///
/// This constructor currently has no failure cases.
pub fn file_bypass<'a>(
    path: &str,
    args: impl IntoIterator<Item = &'a str>,
) -> std::io::Result<Command> {
    let normalized = common::file_path(path);
    let path = normalized.as_ref();
    file_with_shell_args(path, BYPASS_ARGS, args)
}

/// Builds `powershell <shell_args> -File <path> <args>`.
///
/// `shell_args` replaces the default `-NoLogo -NoProfile` prefix, and an empty list
/// means no prefix; [`file()`] is the default shape.
/// To opt in to execution policy bypass, include `-ExecutionPolicy` followed by `Bypass`.
/// Values after the path are subject to PowerShell script parameter binding.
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
    all.push("-File".into());
    all.push(path.into());
    all.extend(args.into_iter().map(OsString::from));
    Ok(build(all))
}

/// Writes source to a private file and builds `powershell -NoLogo -NoProfile -File <file> <args>`.
///
/// Use [`inline_bypass`] to opt in to execution policy bypass.
///
/// # Errors
///
/// Returns an I/O error if the private source file cannot be created or written.
pub fn inline<'a>(
    script: &str,
    args: impl IntoIterator<Item = &'a str>,
) -> std::io::Result<Command> {
    inline_with_shell_args(script, SCRIPT_ARGS, args)
}

/// Writes source to a private file and builds
/// `powershell -NoLogo -NoProfile -ExecutionPolicy Bypass -File <file> <args>`.
///
/// This is the explicit opt-in counterpart to [`inline`]. Script arguments use
/// native PowerShell parameter binding.
///
/// # Errors
///
/// Returns an I/O error if the private source file cannot be created or written.
pub fn inline_bypass<'a>(
    script: &str,
    args: impl IntoIterator<Item = &'a str>,
) -> std::io::Result<Command> {
    inline_with_shell_args(script, BYPASS_ARGS, args)
}

/// Writes source to a private file and builds `powershell <shell_args> -File <file> <args>`.
///
/// `shell_args` replaces the default `-NoLogo -NoProfile` prefix, and an empty list
/// means no prefix; [`inline()`] is the default shape.
/// Script arguments use native PowerShell parameter binding. The execution policy is not
/// bypassed unless `shell_args` explicitly includes `-ExecutionPolicy Bypass`.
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
    // Windows PowerShell 5.1 interprets UTF-8 without a BOM in the legacy system encoding.
    #[cfg(windows)]
    let source = format!(
        "\u{feff}{}",
        script.strip_prefix('\u{feff}').unwrap_or(script)
    );
    #[cfg(windows)]
    let script = source.as_str();
    let path = common::temp_file(script, "ps1")?;
    let mut all: Vec<OsString> = shell_args.into_iter().map(OsString::from).collect();
    all.push("-File".into());
    all.push(path.path().as_os_str().to_owned());
    all.extend(args.into_iter().map(OsString::from));
    Ok(path.attach(build(all)))
}

/// Runs `text` as a file when it is one line ending in `.ps1`, and inline otherwise.
///
/// Use [`script_bypass`] to opt in to execution policy bypass.
///
/// # Errors
///
/// Returns an I/O error if the private source file cannot be created or written.
pub fn script<'a>(text: &str, args: impl IntoIterator<Item = &'a str>) -> std::io::Result<Command> {
    match common::script_file(text, &[".ps1"]) {
        Some(path) => file(path, args),
        None => inline(text, args),
    }
}

/// Runs `text` as a file when it is one line ending in `.ps1`, and inline otherwise,
/// with `-ExecutionPolicy Bypass`.
///
/// This is the explicit opt-in counterpart to [`script`], dispatching to
/// [`file_bypass`] or [`inline_bypass`].
///
/// # Errors
///
/// Returns an I/O error if the private source file cannot be created or written.
pub fn script_bypass<'a>(
    text: &str,
    args: impl IntoIterator<Item = &'a str>,
) -> std::io::Result<Command> {
    match common::script_file(text, &[".ps1"]) {
        Some(path) => file_bypass(path, args),
        None => inline_bypass(text, args),
    }
}
