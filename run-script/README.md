# neotales-run-script

Builds `neotales-exec` commands for 28 script runtimes.

[![Neotales](https://github.com/neotales/brand/raw/main/assets/logo.png)](https://github.com/neotales/rs-exec)

[![crates.io](https://img.shields.io/crates/v/neotales-run-script.svg)](https://crates.io/crates/neotales-run-script)
[![docs.rs](https://docs.rs/neotales-run-script/badge.svg)](https://docs.rs/neotales-run-script)
[![CI](https://github.com/neotales/rs-exec/actions/workflows/ci.yml/badge.svg)](https://github.com/neotales/rs-exec/actions/workflows/ci.yml)

By [x0craft](https://github.com/x0craft).

## Install

```sh
cargo add neotales-run-script
```

## What you can do 🧰

**Pass arguments without inserting them into source.** This example requires Bash. The wrapper
supplies `$0` so the first argument is available as `$1`.

```rust,no_run
use neotales_run_script::bash;

fn main() -> Result<(), Box<dyn std::error::Error>> {
	let command = bash::inline(r#"printf '%s\n' "$1""#, ["hello world"])?;
	let output = command.output()?;
	output.to_error()?;
	assert_eq!(output.text().trim_end(), "hello world");
	Ok(())
}
```

`file`, `inline`, and `script` return `io::Result<Command>`. `new` returns a bare command without
script flags. Call `output()` to execute and capture, `run()` to execute with inherited final
output, or `pipe()` to connect another command. Prefer `file` or `inline` for explicit intent.
`script` treats a single line ending in a known extension as a path.

**Choose runtime options explicitly.** Deno file execution does not grant all permissions by
default. `deno::file_with_shell_args("app.ts", ["run", "-A"], [])` grants all permissions. Deno
inline source is materialized privately and uses `deno run` without `-A` by default; this is not a
sandbox. On Windows, opt in to PowerShell policy
bypass by including `["-ExecutionPolicy", "Bypass"]` in the flags for `*_with_shell_args`.
PowerShell passes source through `-File` and retains its native script parameter binding.

Explicit opt-in helpers are available without changing the safe defaults: Deno's
`deno::{file_allow_all, inline_allow_all, script_allow_all}` build `deno run -A <path> <args>`
(`-A` is Deno's `--allow-all`), and PowerShell's
`{pwsh,powershell}::{file_bypass, inline_bypass, script_bypass}` build
`pwsh`/`powershell -NoLogo -NoProfile -ExecutionPolicy Bypass -File <path> <args>`. The default
`file`, `inline`, and `script` helpers for Deno, `pwsh`, and `powershell` still do not pass `-A`
or `-ExecutionPolicy Bypass`.

**Use private temporary files for inline source.** File-backed adapters such as Go, Lua, and
PowerShell attach the temporary file and its directory to the returned command. Managed
execution removes both after waiting, including on failure. Dropping an unused command attempts
the same cleanup. Caller-supplied paths are not owned. To use raw `spawn()`, save the path from
`temp_file()` and call `persist_temp_file()` before spawn. Remove the file and directory yourself
after the child is finished.

On Unix the directory and file use `0700` and `0600`. On Windows the crate uses the local
application data known folder, rejects reparse points, and relies on inherited ACLs. It does
not install a custom ACL or isolate files from other processes running as the same user.

**Use each runtime's argument rules.** `cmd::inline` takes trusted, single-line command text.
`cmd::file` accepts batch paths in a restricted character set. Both reject script arguments.
AWK operands are filenames or assignments, and Nushell flags bind to `main`. Go rejects a
first argument ending in `.go` because it would consume the argument as another source file.
Go, .NET, and uv may build source or resolve dependencies. Windows Bash resolves the executable
before converting paths for the built-in WSL launcher. That conversion requires a local drive
and default WSL mounts; relative paths use the current directory at construction.

Runtime discovery honors registered overrides such as `RUN_NODE_EXE`. If no registry candidate
is usable, the bare program name is left for the operating system to resolve at spawn.

## Licence

[MIT](https://github.com/neotales/rs-exec/blob/dev/run-script/LICENSE.md)
