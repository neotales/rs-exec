# rs-exec

Three crates, layered on `neotales-exec`:

- `neotales-exec` runs external commands and pipelines with owned, chainable commands modelled
  after `std::process::Command` and no shell, and finds the executable a caller needs to name.
- `neotales-run-script` builds `neotales-exec` commands for the argument shapes bash, brush, sh,
  zsh, fish, node, bun, deno, Go, .NET, PowerShell, cmd, Python, Ruby, Perl, Lua, uv, PHP, Julia,
  Elixir, Groovy, Racket, Dart, R, Tcl, awk, and Nushell expect.
- `neotales-exec-script` parses and runs portable `.vrun` command scripts with `export`, `dotenv`,
  pipelines, logical chains, grouping, I/O redirections, and Go template (`neotales-gotmpl` +
  `neotales-sprig`) rendering.

`neotales-run-script` and `neotales-exec-script` depend on `neotales-exec`. The edge does not run
the other way: the runner knows nothing about a script runtime, and a caller that only runs
processes never pulls one in.

By [x0craft](https://github.com/x0craft).

[![Neotales](https://github.com/neotales/brand/raw/main/assets/logo.png)](https://github.com/neotales/rs-exec)

| Crate | Directory | README |
| --- | --- | --- |
| `neotales-exec` | `exec/` | [exec/README.md](exec/README.md) |
| `neotales-run-script` | `run-script/` | [run-script/README.md](run-script/README.md) |
| `neotales-exec-script` | `exec-script/` | [exec-script/README.md](exec-script/README.md) |

All three crates share one version and one tag, and `release.yml` publishes `neotales-exec` first
because `neotales-run-script` and `neotales-exec-script` name it as a dependency.
