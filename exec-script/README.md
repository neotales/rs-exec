# neotales-exec-script

Parses and runs portable `.vrun` command scripts without a shell interpreter for `.vrun` source.

[![Neotales](https://github.com/neotales/brand/raw/main/assets/logo.png)](https://github.com/neotales/rs-exec)

[![Crates.io](https://img.shields.io/crates/v/neotales-exec-script.svg)](https://crates.io/crates/neotales-exec-script)
[![Documentation](https://docs.rs/neotales-exec-script/badge.svg)](https://docs.rs/neotales-exec-script)
[![CI](https://github.com/neotales/rs-exec/actions/workflows/ci.yml/badge.svg)](https://github.com/neotales/rs-exec/actions/workflows/ci.yml)

## Install

```sh
cargo add neotales-exec-script
```

## What you can do

**▶️ Run a script and inspect its status and output.** The runner owns the script's cwd and environment;
external commands are launched directly, subject to the operating system's executable handling.

```rust
use neotales_exec_script::Runner;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let output = Runner::new().env_clear().output(
        r#"
        export GREETING="hello"
        for name in world {
            echo "$GREETING $name"
        }
        "#,
    )?;
    assert!(output.is_ok());
    assert_eq!(output.text().trim(), "hello world");
    Ok(())
}
```

**Stream a here-document through a pipeline.** Pipeline transport is separate from the cap on final
captured output. Stages in a multi-command pipeline are isolated; their environment changes do not
mutate the enclosing script.

```rust
use neotales_exec_script::Runner;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let output = Runner::new()
        .env_clear()
        .output("cat <<EOF | cat\nplatform=$VAEL_OS\nEOF\n")?;
    assert_eq!(output.lines(), [format!("platform={}", std::env::consts::OS)]);
    Ok(())
}
```

**Use control flow, data, and runtime facts.** `.vrun` supports conditionals, `try`/`catch`, switch
arms, `for` and `while` loops, positional arguments, checked integer arithmetic, and read-only
`$VAEL_OS`, `$VAEL_ARCH`, `$VAEL_OS_FAMILY`, `$VAEL_EXE_SUFFIX`, and `$VAEL_PATH_SEP`. The
[language specification](https://github.com/neotales/rs-exec/blob/dev/exec-script/docs/vrun-spec.md)
defines grammar, limits, redirections, and utility profiles. This is not POSIX shell; functions,
modules, and a REPL are not provided.

Each run defaults to at most 100,000 loop-body entries and five minutes of elapsed time. Configure
those limits with `Runner::max_loop_iterations` and `Runner::timeout`. Diagnostic logging inherited
from the process-wide `neotales-exec` logger is opt-in via `Runner::inherit_exec_logger(true)`.
`ScriptOutput` exposes per-stream truncation metadata with `stdout_truncated()` and
`stderr_truncated()`.

**Use portable fallback utilities when a command is absent.** An installed executable on the
effective `PATH` takes precedence. Fallbacks include `echo`, `print`, `printf`, `cat`, `which`,
`mkdir`, `sleep`, `rm`, `cp`, `mv`, and `touch`, with documented common option subsets.
Unrecognized executable formats return status `126` on Linux and Windows. On macOS, Darwin's
`posix_spawnp`/`execvp` can retry via `/bin/sh` when an executable without a Mach-O header or `#!`
shebang gets `ENOEXEC`. Malformed or incompatible Mach-O binaries rejected with `EBADEXEC` or
`EBADARCH` return `126`.

## Licence

[MIT](https://github.com/neotales/rs-exec/blob/dev/exec-script/LICENSE.md)
