//! .NET commands.

use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::sync::Once;

use neotales_exec::{Command, Executable, register_if_absent};

use crate::common;

const NAME: &str = "dotnet";
const EXTENSIONS: [&str; 7] = [
    ".cs", ".csx", ".dll", ".exe", ".csproj", ".fsproj", ".vbproj",
];

#[cfg(windows)]
const VARIABLE: &str = "RUN_WIN_DOTNET_EXE";
#[cfg(not(windows))]
const VARIABLE: &str = "RUN_DOTNET_EXE";

static REGISTER: Once = Once::new();

fn ensure_registered() {
    REGISTER.call_once(|| {
        register_if_absent(NAME, {
            let mut executable = Executable::new(NAME).variable(VARIABLE);
            executable.windows = vec![
                "${HOME}\\.dotnet\\dotnet.exe".to_owned(),
                "${LOCALAPPDATA}\\dotnet\\dotnet.exe".to_owned(),
                "${ProgramFiles}\\dotnet\\dotnet.exe".to_owned(),
                "%ProgramFiles(x86)%\\dotnet\\dotnet.exe".to_owned(),
            ];
            executable.linux = vec![
                "$HOME/.dotnet/dotnet".to_owned(),
                "$HOME/.local/share/dotnet/dotnet".to_owned(),
                "/usr/local/bin/dotnet".to_owned(),
                "/usr/bin/dotnet".to_owned(),
                "/bin/dotnet".to_owned(),
            ];
            executable
        });
    });
}

fn build(args: Vec<OsString>) -> Command {
    ensure_registered();
    common::command(NAME, args)
}

/// Builds `dotnet` with `args` and no script.
pub fn new<'a>(args: impl IntoIterator<Item = &'a str>) -> Command {
    build(args.into_iter().map(OsString::from).collect())
}

/// Builds the command for one file.
///
/// `.cs` and `.csx` become `dotnet run --file <path> -- <args>`, `.dll` and `.exe` become
/// `dotnet <path> <args>`, and everything else becomes `dotnet run --project <path> -- <args>`.
/// The `--` separator is left out when there are no program arguments.
/// The SDK can restore dependencies and use the project's launch profile.
///
/// # Errors
///
/// This constructor currently has no failure cases.
pub fn file<'a>(
    path: impl AsRef<Path>,
    args: impl IntoIterator<Item = &'a str>,
) -> std::io::Result<Command> {
    let path = common::native_file_path(path.as_ref());
    let extension = path.extension().and_then(OsStr::to_str).unwrap_or_default();
    let route = match extension {
        "cs" | "csx" => Some("--file"),
        "dll" | "exe" => None,
        _ => Some("--project"),
    };
    Ok(file_command(path.as_ref(), route, args))
}

fn file_command<'a>(
    path: &Path,
    route: Option<&str>,
    args: impl IntoIterator<Item = &'a str>,
) -> Command {
    let mut all = Vec::new();
    if let Some(route) = route {
        all.extend(["run".into(), route.into()]);
    }
    all.push(path.as_os_str().to_owned());
    let mut args = args.into_iter().peekable();
    if route.is_some() && args.peek().is_some() {
        all.push("--".into());
    }
    all.extend(args.map(OsString::from));
    build(all)
}

/// Writes `script` to a fresh private `.cs` file in the user's directory and
/// builds the `.cs` file form.
///
/// On Windows privacy relies on the per-user `LocalAppData` directory and reparse-point refusal,
/// not a custom ACL.
///
/// The command owns the file and private directory; [`Command::temp_file`] exposes the path.
///
/// # Errors
///
/// Returns the I/O error when the private directory or the file cannot be created or written.
pub fn inline<'a>(
    script: &str,
    args: impl IntoIterator<Item = &'a str>,
) -> std::io::Result<Command> {
    let path = common::temp_file(script, "cs")?;
    let command = file_command(path.path(), Some("--file"), args);
    Ok(path.attach(command))
}

/// Runs `text` as a file when it is one line ending in a known .NET extension, and inline
/// otherwise.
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
