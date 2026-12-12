//! Go commands.
//!
//! The module is `golang` because `go` is a Rust keyword.

use std::ffi::OsString;
use std::io;
use std::path::{Component, Path};
use std::sync::Once;

use neotales_exec::{Command, Executable, register_if_absent};

use crate::common;

const NAME: &str = "go";
const EXTENSIONS: [&str; 1] = [".go"];

#[cfg(windows)]
const VARIABLE: &str = "RUN_WIN_GO_EXE";
#[cfg(not(windows))]
const VARIABLE: &str = "RUN_GO_EXE";

static REGISTER: Once = Once::new();

fn ensure_registered() {
    REGISTER.call_once(|| {
        register_if_absent(NAME, {
            let mut executable = Executable::new(NAME).variable(VARIABLE);
            executable.windows = vec![
                "${ProgramFiles}\\Go\\bin\\go.exe".to_owned(),
                "${ChocolateyInstall}\\lib\\go\\tools\\go\\bin\\go.exe".to_owned(),
            ];
            executable.linux = vec![
                "${HOME}/.local/shared/go/bin/go".to_owned(),
                "/usr/local/go/bin/go".to_owned(),
                "/usr/local/bin/go".to_owned(),
                "/usr/bin/go".to_owned(),
            ];
            executable
        });
    });
}

fn build(args: Vec<OsString>) -> Command {
    ensure_registered();
    common::command(NAME, args)
}

/// Builds `go` with `args` and no script.
pub fn new<'a>(args: impl IntoIterator<Item = &'a str>) -> Command {
    build(args.into_iter().map(OsString::from).collect())
}

/// Builds `go run <path> <args>`.
///
/// # Errors
///
/// Returns `InvalidInput` if the path is not a local `.go` file path, if the filename starts with
/// `-` (rejected by Go), or if the first app argument ends in `.go` (Go would treat it as another
/// source file). Use a preceding app argument to pass later arguments that end in `.go`.
pub fn file<'a>(path: &str, args: impl IntoIterator<Item = &'a str>) -> std::io::Result<Command> {
    let normalized = common::native_file_path(Path::new(path));
    if normalized.extension() != Some(std::ffi::OsStr::new("go"))
        || normalized
            .file_name()
            .is_some_and(|name| name.as_encoded_bytes().starts_with(b"-"))
        || path.contains("://")
        || (cfg!(windows)
            && matches!(
                normalized.components().next(),
                Some(Component::Prefix(prefix)) if !matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_))
            ))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Go script must be a local .go file path",
        ));
    }
    let mut all = vec!["run".into(), normalized.as_os_str().to_owned()];
    append_app_args(&mut all, args)?;
    Ok(build(all))
}

// Go tests the whole argument with strings.HasSuffix, including ".go" itself.
#[allow(clippy::case_sensitive_file_extension_comparisons)]
fn append_app_args<'a>(
    command: &mut Vec<OsString>,
    args: impl IntoIterator<Item = &'a str>,
) -> io::Result<()> {
    let mut args = args.into_iter().peekable();
    if args.peek().is_some_and(|first| first.ends_with(".go")) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "go run would treat the first argument as a source file",
        ));
    }
    command.extend(args.map(OsString::from));
    Ok(())
}

/// Writes `script` to a fresh private file in the user's directory and builds
/// `go run <file> <args>`.
///
/// On Windows privacy relies on the per-user `LocalAppData` directory and reparse-point refusal,
/// not a custom ACL.
///
/// The command owns the file and private directory; [`Command::temp_file`] exposes the path.
///
/// # Errors
///
/// Returns an I/O error if the private script cannot be written or the first app argument ends
/// in `.go`.
pub fn inline<'a>(
    script: &str,
    args: impl IntoIterator<Item = &'a str>,
) -> std::io::Result<Command> {
    let path = common::temp_file(script, "go")?;
    let mut all: Vec<OsString> = vec!["run".into(), path.path().as_os_str().to_os_string()];
    append_app_args(&mut all, args)?;
    Ok(path.attach(build(all)))
}

/// Runs `text` as a file when it is one line ending in `.go`, and inline otherwise.
///
/// # Errors
///
/// Returns `InvalidInput` for an unsupported file path or an I/O error when source is written.
pub fn script<'a>(text: &str, args: impl IntoIterator<Item = &'a str>) -> std::io::Result<Command> {
    match common::script_file(text, &EXTENSIONS) {
        Some(path) => file(path, args),
        None => inline(text, args),
    }
}
