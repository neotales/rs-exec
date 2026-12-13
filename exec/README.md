# neotales-exec

Runs external commands and pipelines with owned builders and no shell evaluation.

[![Neotales](https://github.com/neotales/brand/raw/main/assets/logo.png)](https://github.com/neotales/rs-exec)

[![crates.io](https://img.shields.io/crates/v/neotales-exec.svg)](https://crates.io/crates/neotales-exec)
[![docs.rs](https://docs.rs/neotales-exec/badge.svg)](https://docs.rs/neotales-exec)
[![CI](https://github.com/neotales/rs-exec/actions/workflows/ci.yml/badge.svg)](https://github.com/neotales/rs-exec/actions/workflows/ci.yml)

By [x0craft](https://github.com/x0craft).

## Install

```sh
cargo add neotales-exec
```

## What you can do 🚀

**Run a command and capture its output.** This example uses `sh` on Unix and `cmd.exe` on Windows.

```rust
use neotales_exec::Command;
use std::time::Duration;

fn main() -> Result<(), neotales_exec::Error> {
	let command = if cfg!(windows) {
		Command::new("cmd.exe").args(["/d", "/c", "echo", "hello"])
	} else {
		Command::new("sh").args(["-c", "printf hello"])
	};
	let output = command.timeout(Duration::from_secs(5)).output()?;
	output.to_error()?;
	assert_eq!(output.text().trim(), "hello");
	Ok(())
}
```

`output()` defaults to EOF on stdin and captures stdout and stderr. Explicit handles such as
`.stderr(Stdio::null())` take precedence. `exec()` defaults to inherited streams, `run()` forces
final stdout and stderr to inherit, and `quiet()` discards all three. `status()` reports the native
exit status and drains explicit output pipes without retaining their bytes. Only `spawn()` is raw:
the caller must close or drain its pipes and wait for or terminate the child.
Use `merge_stderr(true)` with stdout left unset to capture both descriptors in one stdout
pipe or forward them together to the next pipeline stage. The shared pipe preserves the order
of writes and uses stdout's limit; raw `spawn()` ignores merging.

**Pipe commands and inspect each stage.** `.pipe(next)` connects adjacent stages by default.
`Output::stages()` borrows each stage in order, including the last stage's top-level buffers.
Only the last stage determines success. An earlier Unix signal appears as `128 + signal`.
`Command::parse` and `pipe_parse` split quoted arguments, without expansion or shell evaluation.

**Set a capture limit or timeout.** `max_output_bytes` limits each captured stream, not pipeline
transport. Use `max_stdout_bytes` or `max_stderr_bytes` to override the fallback for one stream.
The default policy retains a prefix and drains the rest. Choose `fail_on_output_limit(true)`
to terminate on overflow, or set `fail_on_stdout_limit` and `fail_on_stderr_limit` independently.
Pipeline-wide limits and overflow policies override the stage settings. The monotonic timeout
starts before launch and includes pipe drain. A synchronous OS spawn or log hook cannot be
interrupted.
Timeouts and aborting limits on potentially captured streams enable Unix process groups or Windows
job objects for every stage. Limits on merged-away stderr, forwarded non-final stdout, streams
discarded by `quiet()` or `status()`, final streams inherited by `run()`, and streams left inherited
by `exec()` do not trigger isolation. For other streams, an explicit `Stdio` still counts: safe Rust
cannot tell before spawn whether the handle is `Stdio::piped()`.
Unix descendants that leave the group are outside its control. Cleanup signals remaining stages
and has a separate grace period. Incomplete cleanup is reported as an error, but
an already-exited process group does not count as incomplete or mask the output-limit error.
Windows jobs currently lack kill-on-close, so host death cannot guarantee descendant termination.
On Unix, a normal leader exit with closed pipes can leave descendants running; defining stronger
normal-exit descendant semantics and Windows kill-on-close are tracked for 0.2.0.

**Resolve a program before starting it.** `resolve_executable` accepts an absolute working
directory, explicit `PATH` and `PATHEXT`, and ordered candidates. Run the absolute path it returns
to avoid a second PATH search. On Windows the finder accepts only `.exe` paths to avoid
launch-time suffix substitution. `which` and `find` use the caller's environment.

Default debug and error text omit arguments, environment values, and captured bytes. Fields,
accessors, and log hooks are deliberate ways to read that data. Redaction does not change what a
child writes to an inherited stream.

## Licence

[MIT](https://github.com/neotales/rs-exec/blob/dev/exec/LICENSE.md)
