# neotales-exec

Runs external programs and pipelines with owned, chainable commands modelled after
`std::process::Command` and no shell.

By [x0craft](https://github.com/x0craft).

[![Neotales](https://github.com/neotales/brand/raw/main/assets/logo.png)](https://github.com/neotales/rs-exec)

<!-- badges: crates.io, docs.rs, CI. Add once the first version exists. -->

## Install 📦

```sh
cargo add neotales-exec
```

## What you can do 🚀

**Build a command, run it, read the result.** `output()` captures stdout and stderr and leaves
stdin empty unless configured with `.stdin(...)`. A non-zero exit is data, not an error.
Both `status` (`std::process::ExitStatus`) and shell-style `code` (`i32`) are recorded, and
`is_ok` / `to_error` decide what it means.

```rust,no_run
use neotales_exec::Command;

let out = Command::new("echo").arg("hello").output().unwrap();
assert!(out.is_ok());
assert!(out.status.success());
assert_eq!(out.code, 0);
assert_eq!(out.text().trim(), "hello");
```

**Bound output, enforce timeouts, and isolate process trees.** Use `max_output_bytes(...)`
with the default truncating policy (`stdout_truncated` / `stderr_truncated`), switch to
`fail_on_output_limit(true)` / `OutputLimitPolicy::Abort` to abort on overflow, set `timeout(...)`,
or opt into `isolate_process_tree(true)` so cleanup terminates descendant processes as well.
Application-wide defaults can be configured with `set_defaults` / `CommandDefaults` and overridden
per command.

**Parse command text without a shell.** `parse` splits quoting through `neotales_args`. It never
expands `$HOME`, never runs `$(...)`, and needs no `sh -c`.

```rust,no_run
use neotales_exec::Command;

let out = Command::parse("echo 'hello world'").unwrap().output().unwrap();
assert_eq!(out.lines(), ["hello world"]);
```

**Inspect and shape commands like `std::process::Command`.** Configure `env`, `envs`, `env_remove`,
`env_clear`, `current_dir`, `stdin`, `stdout`, and `stderr`, and inspect them with `get_program`,
`get_args`, `get_envs`, `get_env`, and `get_current_dir`.

```rust
use std::process::Stdio;
use neotales_exec::Command;

let cmd = Command::new("env")
    .env("MODE", "test")
    .current_dir(".")
    .stdout(Stdio::piped());

assert_eq!(cmd.get_program(), "env");
assert_eq!(cmd.get_env("MODE"), Some(std::ffi::OsStr::new("test")));
assert_eq!(cmd.get_current_dir(), Some(std::path::Path::new(".")));
```

**Pipe stages.** Every stage starts before the first wait, so a full pipe buffer cannot deadlock.
The result describes the last stage. A signal on an earlier stage is recorded on that stage as
`128` plus the signal number and does not fail the pipeline. The earlier stages stay in `stages`,
each with its own stderr.

```rust,no_run
use neotales_exec::Command;

let out = Command::new("echo")
    .arg("Hello World")
    .pipe(Command::new("grep").arg("Hello"))
    .pipe_parse("cat")
    .unwrap()
    .output()
    .unwrap();

assert_eq!(out.text(), "Hello World\n");
assert_eq!(out.stages.len(), 3);
```

**Choose what the process sees.** `exec()` keeps `std::process::Command` defaults or whatever you
configured via `.stdin()`, `.stdout()`, and `.stderr()`, `run()` inherits all three, `quiet()`
discards all three, `output()` captures, and `spawn()` / `status()` expose the standard handle and
exit status directly. A stream routed with `.stdout_sink(...)` / `.stderr_sink(...)` instead is
supervised by this crate: honored by `exec()` and `output()`, rejected explicitly by `spawn()` and
`status()`, and overridden by the forced streams of `run()` and `quiet()`.

```rust,no_run
use neotales_exec::Command;

let status = Command::new("make").arg("test").exec().unwrap();
status.to_error().unwrap();
```

**Log every execution with disposable handles.** `add_logger` attaches a global or per-command hook that
fires once per execution, immediately before it starts — or once per
`try_into_std_for_spawn` conversion, which is the log event rather than the eventual std spawn —
and gets a snapshot with no environment in it.
Call `.detach()` on the returned `LoggerHandle` to stop intercepting future executions.

```rust
use neotales_exec::{Command, CommandView, add_logger};

let handle = add_logger(|view: &CommandView| {
    eprintln!("run {}", view.program.to_string_lossy());
});

let mut command = Command::new("echo").arg("hello");
let cmd_handle = command.add_logger(|view: &CommandView| {
    eprintln!("about to run {:?}", view.args);
});

cmd_handle.detach();
handle.detach();

// Nothing runs until output(), exec(), run(), quiet(), spawn(), or status() is called.
let _command = command.disable_logger();
```

**Hand a command to your own spawner.** `try_into_std_for_spawn()` consumes a command and returns a
`PreparedSpawn` holding the exact `std::process::Command` (program, arguments including Windows
raw-argument markers, environment, working directory, and stdio) plus any `with_temp_file`
metadata. Validation happens before hooks fire: active sinks and effective timeouts, output limits,
or isolation that a std command cannot enforce are rejected with a typed
`Error::UnsupportedConversion` instead of being silently dropped — call `.ignore_defaults()` first
if you deliberately want the historical raw-spawn semantics, ignoring global defaults. Hooks fire
exactly once, at conversion: call it immediately before handing the std command to your spawner
(for example `process_wrap` under a job object), spawn it once, and do not mutate the logged
program, args, or cwd afterwards; later std spawns are not intercepted.

```rust,no_run
use neotales_exec::Command;

let prepared = Command::new("make")
    .arg("test")
    .ignore_defaults()
    .try_into_std_for_spawn()
    .unwrap();
let _held_temp_file = &prepared.temporary_file; // caller-owned; never deleted by conversion

let mut wrapped = process_wrap::std::CommandWrap::from(prepared.command);
#[cfg(windows)]
wrapped.wrap(process_wrap::std::JobObject);
let _child = wrapped.spawn().unwrap();
```

**Resolve tools by name or pattern.** `find` checks the registered environment variable, then an
explicit path, then the per-platform candidates. `which` searches `PATH` and requires the executable
bit on Unix, and `which_all` returns every match for a name or glob pattern.

```rust
use neotales_exec::{Executable, find, register, which, which_all};

register(
    "mytool",
    Executable {
        name: "mytool".to_owned(),
        variable: "MYTOOL_EXE".to_owned(),
        linux: vec!["/usr/local/bin/mytool".to_owned()],
        ..Executable::default()
    },
);

// Err when nothing matches, and the caller decides what to fall back to.
let _ = find("mytool", None);
let _ = which("sh");
let _ = which_all("sh*", None);
```

## Licence

[MIT](LICENSE.md)
