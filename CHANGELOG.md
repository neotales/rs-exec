# Changelog

## 0.1.0

All three crates graduate together. Upgrade them in one change: both script crates require
the exact matching `neotales-exec` release. The normal dependency graph contains no prereleases.

### neotales-exec

- Managed `status`, `output`, `exec`, `run`, and `quiet` now share supervised wait and cleanup.
  A managed deadline starts before spawning; raw `spawn()` is still caller-managed.
- `status()` returns the native `ExitStatus`. `Error::Terminated` carries that status; downstream
  exhaustive error matches need a wildcard. Default diagnostic formatting omits raw input and output.
- Replace `output.stages` field access with `stages()`, `stage(index)`, `last_stage()`, or
  `stage_count()`. Stage byte slices borrow the same final-stage output that the result owns.
- Use fluent `WhichOptions` and `Executable` configuration in place of public struct literals.
  `resolve_executable` takes explicit cwd, PATH, PATHEXT, and candidates and returns an absolute
  path or a missing, denied, or I/O error. Relative search roots no longer use a stale cache.
- Use `with_defaults` to supply a policy snapshot. `new_owned` and `args_owned` take owned process
  arguments. `with_owned_temp_file` attaches cleanup to managed execution; callers taking a raw
  child must explicitly keep its owned script with `persist_temp_file`.

### neotales-run-script

- All runtime `file`, `inline`, and `script` constructors return `io::Result<Command>`. Add `?`
  (or handle the I/O error) before calling a command builder or execution method. The raw `new`
  constructors remain builders.
- Materialized inline source now belongs to its command and is cleaned up on managed execution
  or drop. Use `persist_temp_file` before raw `spawn` if the child needs the file.
- Deno no longer defaults to all permissions; pass `-A` deliberately when needed. PowerShell
  and `pwsh` no longer default to bypassing execution policy. Their inline calls use private
  `-File` scripts. Node places `--` before inline arguments; `cmd` rejects unsupported argument
  forms rather than interpreting them as ordinary argv.

### neotales-exec-script

- Remove `Runner::{templates,render,data}`, `Error::Template`, `Value`, and the `neotales-args`
  re-exports. Pass data with `env`/`args`; `Runner::args_line` remains available. Scripts containing
  template-shaped text now parse it as ordinary `.vrun` source. Use `$VAEL_OS` and the other
  read-only runtime facts instead of a separate rendering pass.
- Parse once with `Script::parse`, then reuse it with `Runner::run_parsed` or `output_parsed`.
  Public AST/result types are non-exhaustive. Match errors with a wildcard.
- Loops, checked arithmetic, `"$@"`, `$#`, `shift`, `set -e`/`set +e`, `!`, here-strings,
  heredocs, and ordered descriptor duplication are defined in the
  [`.vrun` specification](exec-script/docs/vrun-spec.md). Startup initializes `PWD`; an
  absent positional argument expands to empty. Quoted command names are not control keywords.
- Multi-stage pipelines stream concurrently and isolate **all** stages. Move `cd`, `export`,
  `set`, and `shift` out of a pipeline to change the parent state. `max_output_bytes` limits
  final capture only; oversized intermediate materialization returns an error. A shared loop
  budget and deadline apply even inside substitutions and `try`.
- PATH lookup launches the exact path it finds, without injecting a Windows Git directory.
  Direct paths and denied or non-executable files never trigger a portable fallback. Fallbacks
  now include `sleep`, `rm`, `cp`, `mv`, and `touch`.

## 0.0.0-alpha.6

Last alpha workspace version and the migration baseline for 0.1.0.
