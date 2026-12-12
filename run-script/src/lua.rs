//! Lua commands.

use std::ffi::OsString;
use std::sync::Once;

use neotales_exec::{Command, Executable, register_if_absent};

use crate::common;

const NAME: &str = "lua";
const EXTENSIONS: [&str; 1] = [".lua"];
const VARIABLE: &str = "RUN_LUA_EXE";

static REGISTER: Once = Once::new();

fn ensure_registered() {
    REGISTER.call_once(|| {
        register_if_absent(NAME, {
            let mut executable = Executable::new(NAME).variable(VARIABLE);
            executable.windows = vec!["${ProgramFiles}\\Lua\\lua.exe".to_owned()];
            executable.linux = vec![
                "/usr/bin/lua".to_owned(),
                "/usr/bin/lua5.4".to_owned(),
                "/usr/bin/lua5.3".to_owned(),
                "/usr/local/bin/lua".to_owned(),
            ];
            executable
        });
    });
}

fn build(args: Vec<OsString>) -> Command {
    ensure_registered();
    common::command(NAME, args)
}

/// Builds `lua` with `args` and no script.
pub fn new<'a>(args: impl IntoIterator<Item = &'a str>) -> Command {
    build(args.into_iter().map(OsString::from).collect())
}

/// Builds `lua <path> <args>`.
///
/// # Errors
///
/// This constructor currently has no failure cases.
pub fn file<'a>(path: &str, args: impl IntoIterator<Item = &'a str>) -> std::io::Result<Command> {
    let normalized = common::file_path(path);
    let path = normalized.as_ref();
    let mut all: Vec<OsString> = vec![path.into()];
    all.extend(args.into_iter().map(OsString::from));
    Ok(build(all))
}

/// Writes source to a private file so all arguments reach the script as `arg`.
///
/// Lua treats arguments after the filename as script arguments. The private file makes that
/// boundary explicit without needing to infer a script filename in eval mode.
///
/// # Errors
///
/// Returns an I/O error if the private source file cannot be created or written.
pub fn inline<'a>(
    script: &str,
    args: impl IntoIterator<Item = &'a str>,
) -> std::io::Result<Command> {
    let path = common::temp_file(script, "lua")?;
    let mut all: Vec<OsString> = vec![path.path().as_os_str().to_owned()];
    all.extend(args.into_iter().map(OsString::from));
    Ok(path.attach(build(all)))
}

/// Runs `text` as a file when it is one line ending in `.lua`, and inline otherwise.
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
