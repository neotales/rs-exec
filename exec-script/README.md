# neotales-exec-script

Portable command script parser and runner (`.vrun`) built on `neotales-exec`, `neotales-args`,
`neotales-env`, `neotales-dotenv`, `neotales-sprig`, and `neotales-gotmpl`.

By [x0craft](https://github.com/x0craft).

[![Neotales](https://github.com/neotales/brand/raw/main/assets/logo.png)](https://github.com/neotales/rs-exec)

<!-- badges: crates.io, docs.rs, CI. Add once the first version exists. -->

## Install 📦

```sh
cargo add neotales-exec-script
```

## What you can do 🚀

**Run portable scripts without a system shell.** Scripts run directly through `neotales-exec` and
support pipelines (`|`), short-circuiting boolean chains (`&&`, `||`), parenthesized subshell
groups `( ... )`, `;` as a statement separator on one line, bash-style `\` line continuations,
single and double quotes, `$VAR` / `${VAR}` expansion, bare and command-scoped assignments
(`MY_VAR="$(echo "whatever")"`), `$( ... )` command substitution, `if`, `elseif` (`elif`,
`else if`), and `else` blocks with `{ }`, `try` / `catch` blocks that handle a bad exit code,
`switch` / `case` / `default` matching with `fallthrough`, `break`, and `return`, file
redirections (`>`, `>>`, `2>`, `2>>`, `<`), and `< (command)` input substitution.

```rust,no_run
use neotales_exec_script::Runner;

let out = Runner::new()
    .output(
        r#"
        MY_VAR="$(echo "hello")"
        if -n "$MY_VAR" && $EXIT_CODE == 0 {
            (echo "$MY_VAR world" && echo "done") | grep "world"
        } elseif -f "fallback.txt" {
            cat fallback.txt
        } else {
            exit 1
        }
        "#,
    )
    .unwrap();

assert!(out.is_ok());
assert_eq!(out.text().trim(), "hello world");
```

**Built-in directory, environment, and control commands.** Scripts always provide in-process
builtins that work identically across Linux, macOS, and Windows:

| Builtin | Behaviour |
| --- | --- |
| `export KEY=VAL ...` | Sets script environment variables (supports `$VAR` and `$( ... )`). |
| `unset KEY ...` | Removes script environment variables (case-insensitive on Windows). |
| `dotenv PATH ...` | Loads `.env` files relative to the script directory via `neotales-dotenv`. |
| `cd [DIR \| -]` | Changes script directory (`../path`, `HOME` when omitted, `OLDPWD` with `-`). Updates `PWD` and `OLDPWD`. |
| `pwd` and `cwd` | Prints the current script working directory (supports `>`, `\|`, `$( ... )`). |
| `pushd [DIR]` / `popd` | Pushes, swaps, or pops directories on an isolated per-subshell stack and prints it. |
| `exit [CODE]` | Exits the current script or `( ... )` subshell with `CODE` (defaults to `EXIT_CODE`). |
| `return [CODE]` | Leaves the current script or `( ... )` subshell with `CODE` (defaults to `0`), like `exit`. |
| `true` / `false` | Always available regardless of `PATH`; extra arguments are ignored. `true` exits 0 and `false` exits 1, both without output. |

**Portable fallback utilities when missing from `PATH`.** If `echo`, `cat`, `print`, `printf`,
`which`, or `mkdir` is not found on the active script `PATH`, `neotales-exec-script`
automatically runs a built-in portable implementation instead. Any matching executable present on
`PATH` still takes precedence.

- `echo` (`-n`, `-e`, `-E`, combined flags, `\c`, `\0NNN`, `\xHH`)
- `print` (`-n`, `-r`, `--`)
- `printf` (`FORMAT` repetition, widths and precisions including `*`, `%s`, `%b`, `%c`, `%d`, `%i`, `%u`, `%o`, `%x`, `%X`, `%f`, `%F`, `%e`, `%E`, `%g`, `%G`)
- `cat` (files, `-`, `< file`, `< (cmd)`, pipes, `-n`, `-b`, `-s`, `-E`, `--`)
- `which` (`-a`, `-s`, `--`, honours script `PATH` and `PATHEXT` on Windows; a miss for a name written to stderr as `which: no NAME in (PATH)` and exits 1, while `-s` stays quiet)
- `mkdir` and `mkdir -p` (one or more directories relative to the script working directory; no mode bits)

```rust
use neotales_exec_script::Runner;

let out = Runner::new()
    .env("PATH", "")
    .output(
        r#"
        MSG="$(printf '%s=%04d' item 7)"
        echo "$MSG" | cat -n
        "#,
    )
    .unwrap();

assert!(out.is_ok());
assert_eq!(out.lines(), ["     1\titem=0007"]);
```

**Windows Git and OpenSSH `PATH` ordering.** On Windows, `Runner::new()` checks whether
`C:\Program Files\Git\usr\bin` exists on disk and ensures it is included in `PATH` **after** any
OpenSSH directory (system-installed `OpenSSH` or an existing `PATH` entry) so Windows OpenSSH
takes precedence over Git's bundled `ssh`.

**Conditionals and automatic `EXIT_CODE`.** `EXIT_CODE` is updated automatically after
every completed command and line. `if`, `elseif`, and `else` conditions support:

- Boolean literals: `true`, `false`
- Unary file and string tests: `-e` (exists), `-f` (file), `-d` (dir), `-z` (empty), `-n` (non-empty)
- Exact comparisons: `==`, `!=`, `<`, `<=`, `>`, `>=` (`i128`, finite `f64`, or lexicographical string)
- Logical combinators and grouping: `!`, `&&`, `||`, `( ... )`
- Command and pipeline conditions (`0` = true)

**Handle a bad exit code with `try` / `catch`.** A `try` body stops at the first statement whose
final status is non-zero, then runs the first matching catch arm. Numbered arms match the listed
exit codes; a bare `catch` handles any remaining bad code and must come last. The `try` statement's
status is the catch body's status, and `EXIT_CODE` holds the bad code when the catch starts. Hard
errors (a timeout, a wait failure, a bad `cd`) and `exit` are never caught.

```rust
use neotales_exec_script::Runner;

let out = Runner::new()
    .env("PATH", "")
    .output(
        r#"
        try {
            missing-cmd-xyz
        } catch 127 {
            echo "missing: $EXIT_CODE"
        } catch 126 1 {
            echo "failed: $EXIT_CODE"
        } catch {
            echo "other: $EXIT_CODE"
        }
        "#,
    )
    .unwrap();

assert!(out.is_ok());
assert_eq!(out.text().trim(), "missing: 127");
```

**Branch on a value with `switch` / `case`.** The subject in `switch ( WORD )` is expanded once and
compared as an exact string against each label; there is no glob or regex matching. Several labels
may share an arm (`,`-separated), `default:` handles the rest, and `fallthrough` continues into the
next arm. A case ends automatically at the next arm, and `break` leaves the innermost `switch`.
`return` leaves the current script or `( ... )` group, while `exit` still leaves the whole script.

```rust
use neotales_exec_script::Runner;

let out = Runner::new()
    .env("PATH", "")
    .output(
        r#"
        KIND="match5"
        switch ($KIND) {
        case "match4", "match5":
            echo "multi"
            fallthrough
        case "other":
            echo "after"
        default:
            echo "default"
        }
        "#,
    )
    .unwrap();

assert!(out.is_ok());
assert_eq!(out.lines(), ["multi", "after"]);
```

Enable `Runner::fail_fast(true)` to stop after the first failing top-level statement.

**Load `.env` files in-process.** The `dotenv` builtin reads a `.env` file via `neotales-dotenv`,
expands unquoted and double-quoted references against the script environment, and exports the
values to later commands.

```rust,no_run
use neotales_exec_script::Runner;

let out = Runner::new()
    .current_dir(".")
    .output(
        r#"
        dotenv ".env"
        echo "$APP_NAME"
        "#,
    )
    .unwrap();
assert!(out.is_ok());
```

**Target platforms with Go templates and Sprig helpers.** Scripts containing `{{ ... }}` are
pre-rendered with `neotales-gotmpl` and `neotales-sprig`. The default model exposes `.env`,
`.os.platform`, `.os.arch`, `.os.family`, `.os.exe_suffix`, `.os.dll_suffix`, `.os.path_sep`,
`.os.is_windows`, `.os.is_linux`, `.os.is_macos`, `.os.is_unix`, `.cwd`, `.args`, and
`neotales-args`-parsed `.flags` and `.positional`, plus any custom entries added via
`Runner::data`. Use `Runner::templates(false)` to disable template rendering.

Because templates render `.vrun` source before parsing, pass untrusted values as runtime
environment variables (`$VAR`) or positional arguments (`$1`) rather than interpolating them via
`{{ ... }}`.

**Pass and parse CLI arguments with `neotales-args`.** Use `Runner::arg`, `Runner::args`, or
`Runner::args_line` to populate `$1`, `$2`, ..., `.args`, `.flags`, and `.positional`, or use the
re-exported `split_args` and `parse_args` helpers directly.

```rust
use neotales_exec_script::Runner;

let rendered = Runner::new()
    .env("MODE", "release")
    .render(
        r#"
        {{- if eq .os.platform "windows" -}}
        echo "running on windows {{ .env.MODE | upper }}"
        {{- else -}}
        echo "running on {{ .os.platform }}/{{ .os.arch }} {{ .env.MODE | upper }}"
        {{- end -}}
        "#,
    )
    .unwrap();

assert!(rendered.contains("RELEASE"));
```

**Bounded capture and redacted diagnostics.** Use `Runner::max_output_bytes` to cap captured
`stdout` and `stderr` bytes while continuing to drain subprocess pipes, and format `Runner` or
`ScriptOutput` safely with `{:?}` without exposing environment values.

**Default `.vrun` extension (configurable).** `Runner::run_script` and `Runner::output_script`
treat single-line inputs ending in `.vrun` as file paths, and callers can override the extension
with `Runner::extension(".myext")`.

```rust
use neotales_exec_script::Runner;

let runner = Runner::new().extension(".custom");
assert_eq!(runner.get_extension(), ".custom");
assert!(runner.is_script_file("deploy.custom"));
assert!(!runner.is_script_file("echo hi"));
```

## Syntax highlighting 🎨

Editor grammars for `.vrun` (`TextMate`, VS Code, Vim, and Neovim) live in
[`syntaxes/`](syntaxes/README.md).

## Licence

[MIT](LICENSE.md)
