# `.vrun` language specification

This document defines the portable language contract for `neotales-exec-script` 0.1.0.
It is a project-local normative specification, not a promise of POSIX or Bash compatibility.
Where an implementation detail is not specified here, it is not a portable script guarantee.

## Execution model

A `.vrun` program is parsed and interpreted by `Runner`; it does not invoke a shell to parse source.
The runner supplies a script working directory, environment snapshot, positional arguments, runtime
facts, and resource limits. Process execution, file access, sleeps, and utility operations are
effects. A script failure status is distinct from a runtime error such as parse failure, timeout, or
I/O failure.

Commands run in pipelines with concurrent streaming between stages. Do not treat final output
capture limits as limits on intermediate transport. Every stage of a multi-stage pipeline executes
in an isolated environment/state scope; a single-stage stateful builtin can mutate the current
script scope. A group `( ... )` executes in a subshell-like isolated scope. Redirections and child
process effects are not rolled back on failure.

## Source and lexical rules

Input is UTF-8. Newlines and semicolons separate statements; spaces and tabs separate words.
Outside words, carriage returns are horizontal whitespace. An unquoted `#` at a token boundary
starts a comment through the end of the line. A backslash-newline (LF or CRLF) joins the following physical line to the
current logical line.

Single quotes make their contents literal. Double quotes preserve a single word while allowing
variable, command, and arithmetic expansion; backslash escapes `"`, `\`, and `$`, and `\n`, `\t`,
`\r` encode those characters. Unquoted backslash quotes the next escapable metacharacter or
whitespace. Adjacent quoted and unquoted parts form one word. Empty quoted strings are arguments.

The lexer recognizes `|`, `&&`, `||`, `;`, grouping parentheses, block braces, comparisons, and
redirection operators, preferring longer forms such as `2>&1` to `2>`. Bare `&` is an error. Braces
delimit blocks when token boundaries permit. Only whole unquoted words are control keywords:
`"if"` can name a command. Quote or escape punctuation when it must be word data.

Words can contain:

```ebnf
word             = word-part, { word-part } ;
word-part        = literal | quoted-part | scalar | substitution | arithmetic ;
scalar           = "$", name | "$", decimal | "$#"
                 | "${", (name | decimal), [ parameter-op, operand ], "}" ;
parameter-op     = ":" | ":-" | ":=" | ":?" ;
substitution     = "$(", script, ")" ;
arithmetic       = "$((", sum, "))" ;
```

The spelling above is descriptive rather than a complete machine grammar: quoting and escaping
produce word parts before expansion. An expansion within a word does not undergo field splitting
or pathname expansion. Standalone `"$@"` is the exception: it expands to zero or more arguments,
preserving each argument boundary, including empty strings and embedded whitespace. Only argument
and `for` word lists accept this spelling. Active bare `$@`, embedded `$@`, or `"$@"` as a scalar
operand are parse errors. Quoted literal and backslash-escaped spellings remain literal. `$$`
produces one literal `$` in expandable text. `${V:-fallback}` (also `${V:fallback}`) uses the
fallback if `V` is missing or empty. `:=` additionally assigns the fallback to `V`; `:?` makes
missing or empty `V` an error. Expansion of parameter operands is depth-bounded.

Command substitution runs a nested script and substitutes its stdout as one word-part value. It
decodes stdout as UTF-8 with replacement and removes trailing LF (and a CR immediately before
each removed LF). Its stderr remains on the active stderr route.
Unclosed quotes, substitutions, blocks, or groups are parse errors with source locations.

## Statements and precedence

```ebnf
script       = { separator }, [ list, { separator, { separator }, list }, { separator } ] ;
separator    = newline | ";" ;
list         = pipeline, { ("&&" | "||"), { newline }, pipeline } ;
pipeline     = { "!" }, stage, { "|", { newline }, stage } ;
stage        = simple | "break" | "continue" | compound, { redirect } ;
simple       = { redirect }, word, { word | redirect } ;
compound     = group | if | try | switch | for | while ;
group        = "(", script, ")" ;
block        = { newline }, "{", script, "}" ;
if           = "if", condition, block,
               { { newline }, ("elseif" | "elif" | "else", "if"), condition, block },
               [ { newline }, "else", block ] ;
try          = "try", block, catch, { catch } ;
catch        = { newline }, "catch", { signed }, block ;
switch       = "switch", "(", word, ")", { newline }, "{", { separator },
               { "case", word, { [ "," ], word }, ":", script },
               [ "default", ":", script ], "}" ;
for          = "for", name, "in", source, block ;
source       = range | "lines", (substitution | "<", word) | "glob", word
             | { word | '"$@"' } ;
range        = signed, (".." | "..="), signed ;
while        = "while", condition, block ;
condition    = conjunction, { "||", { newline }, conjunction } ;
conjunction  = predicate, { "&&", { newline }, predicate } ;
predicate    = "!", predicate | "(", condition, ")" | "true" | "false"
             | test-op, word | word, compare-op, word | command-pipeline ;
compare-op   = "==" | "!=" | "<" | "<=" | ">" | ">=" ;
test-op      = "-e" | "-f" | "-d" | "-s" | "-L" | "-x" | "-z" | "-n" ;
redirect     = (">" | ">>" | "2>" | "2>>" | "&>" | "&>>" | "<<<"), word
             | "2>&1" | "<", (word | group) | "<<", delimiter ;
sum          = product, { ("+" | "-"), product } ;
product      = unary, { ("*" | "/" | "%"), unary } ;
unary        = ("+" | "-"), unary | "(", sum, ")" | decimal | "$", (name | decimal | "#") ;
signed       = [ "+" | "-" ], decimal ;
decimal      = digit, { digit } ;
name         = (letter | "_"), { letter | digit | "_" } ;
```

In this grammar, letters and digits are ASCII, and whitespace separates unquoted words where
needed. `command-pipeline` is the command predicate syntax with condition connectors ending the
operand, not part of its command list. A whole unquoted range is recognized only if it is the
entire `for` source. `delimiter` is spelled as a bare or quoted word; its matching physical line
has no leading or trailing padding. Empty `try` and `catch` blocks and duplicate catch status
codes are invalid.

Newlines may continue a logical chain or pipeline after its operator. Within a list, `&&` and `||`
are evaluated left-to-right with short-circuiting. A pipeline connects stdout of each stage to stdin
of the next. The pipeline status is the final stage status; there is no `pipefail`. A leading `!`
maps a completed nonzero status to `0` and a completed zero status to `1`. It does not invert an
error or control transfer. Isolated stages see the same starting script state; concurrent writes
to a shared destination need not occur in a fixed order.

`if CONDITION { ... }`, `elseif`/`elif CONDITION { ... }`, optional `else { ... }` select the first
true branch. Conditions support `true`/`false`, unary tests, comparisons, boolean `!`, `&&`, `||`,
parenthesized conditions, or a command/pipeline (status zero is true).

`try { ... } catch [CODE ...] { ... } ... catch { ... }` stops the try body at its first nonzero
completed statement and runs the first matching arm. A bare catch handles any remaining nonzero
status and must be last. Parse, I/O, timeout, and other runtime errors are not exit statuses to catch.
`switch (WORD) { case LABEL[, LABEL...]: ... default: ... }` matches exact expanded strings;
Trailing `fallthrough` proceeds into the next arm unless the current arm transferred control
or stopped on a failure. `break` exits the innermost switch or loop; `continue`
continues the innermost loop. These are rejected where no matching construct is lexically active.
`return` and `exit` stop the current execution scope (the script, group, substitution, or isolated
stage). A grouped script or substitution cannot transfer into its enclosing switch or loop.

`for NAME in WORDS... { ... }` iterates expanded words. The word sources include `"$@"`, integer
ranges `START..END` (exclusive end) and `START..=END` (inclusive end), `lines $(...)`,
`lines < FILE`, and `glob "PATTERN"`. Ranges ascend lazily. `glob` is relative to script cwd,
supports `*` (zero or more characters) and `?` (one character) within each path component, and
returns relative paths with UTF-8 names sorted by bytes. Dotfiles and dot directories do not
match, and `**`, absolute patterns, and `..` are rejected. Subdirectory matching does not follow
directory symlinks. `lines` splits on LF and removes a CR at the end of a line; interior empty
lines are preserved, without adding a blank after a final LF. The loop variable's previous
binding, including absence, is restored on exit. `while CONDITION { ... }` reevaluates its
condition for each iteration.

## Environment, arguments, and status

`export NAME=VALUE ...`, `unset NAME ...`, `dotenv FILE...`, and `cd [DIR|-]` update script state;
`pwd`/`cwd`, `pushd`, and `popd` use the script's directory state. `NAME=VALUE command ...` sets
command-scoped values rather than exporting them into the parent script state. Bare assignments
update the current environment. `PWD` starts at the script cwd, then changes with `cd`, `pushd`,
and `popd`. Source files passed to the host's file APIs are relative to host cwd unless absolute;
script operands are relative to script cwd.

The runner seeds positional parameters as `argv[0] = "vrun"` followed by the arguments supplied by
the caller. `$1` starts at the first user argument; `$#` is the number of user arguments.
`shift [N]` removes N leading user arguments (default 1); invalid counts fail rather than silently
changing values. `shift 0` succeeds without a change; an unset positional expands to empty.

`$VAEL_OS`, `$VAEL_ARCH`, `$VAEL_OS_FAMILY`, `$VAEL_EXE_SUFFIX`, and `$VAEL_PATH_SEP` are immutable,
script-only values. Their names are ASCII case-insensitive on Windows. They cannot be assigned,
exported, unset, loaded through dotenv, assigned via `:=`, or used as a `for` binding. They are
not copied to child process environments or returned in `ScriptOutput.env`. In order, their
values are the target OS name (for example `windows`, `linux`, `macos`), architecture
(`x86_64`, `aarch64`, and so on), OS family (`unix` or `windows`), executable suffix (`.exe`
on Windows, otherwise empty on the supported platforms), and path-component separator (`\`
on Windows, otherwise `/`).

`$EXIT_CODE` is the portable last-status variable; `$?` is not supported. The status of a command
predicate is visible before entering a branch, including `else`; scalar tests do not overwrite
the previous command status while selecting a branch. `set -e` enables fail-fast behavior and `set +e` disables it;
fail-fast starts from the runner's `fail_fast` setting. It stops after a failing completed list, not
inside predicates or by breaking `try` handling.

## Redirections

Redirections can appear on commands and supported compound nodes. They are applied in source order;
opening or truncating a file is an effect and is not undone if a later operation fails.

| Form | Meaning |
| --- | --- |
| `> FILE` | Create/truncate stdout destination |
| `>> FILE` | Append stdout |
| `2> FILE` | Create/truncate stderr destination |
| `2>> FILE` | Append stderr |
| `< FILE` | Read stdin from file |
| `2>&1` | Duplicate the current stdout destination onto stderr at this point |
| `&> FILE` | Route stdout and stderr to a newly opened destination |
| `&>> FILE` | Append stdout and stderr to a destination |
| `<<< WORD` | Supply a here-string as stdin |
| `<<WORD` / `<<'WORD'` | Read a here-document through its delimiter line |
| `< ( SCRIPT )` | Supply process-substitution stdout as stdin |

Open redirects in source order before running the command or block. `>f 2>&1` joins both
streams in `f`; `2>&1 >f` leaves stderr on the original stdout route. Diagnostics for fallback
utilities, failed command launches, and substitutions use the active stderr route. Exact
`/dev/null` discards writes and gives EOF for reads on all supported platforms, before path
resolution. Here-strings supply the expanded word's UTF-8 bytes plus LF. Heredoc bodies are read
after the header newline in operator order. The terminator line is not part of the body. An
unquoted delimiter permits scalar, command and arithmetic expansion without splitting, with
backslash escaping `$`, `\`, or a line continuation. A quoted delimiter makes the body literal.
A missing terminator is a parse error at the opening operator.

## Arithmetic and tests

`$(( EXPR ))` evaluates checked signed 64-bit integer arithmetic: `+`, `-`, `*`, `/`, `%`, unary
`+`/`-`, parentheses, decimal literals and numeric `$NAME`/positional references. Multiplication,
division and remainder outrank addition and subtraction. Operators at equal binary precedence
associate left-to-right. Division truncates toward zero and remainder has the dividend's sign.
Nonnumeric references, division or remainder by zero, and overflow are typed, source-spanned
errors. The minimum literal `-9223372036854775808` is valid; negating it, or dividing it or
taking its remainder by `-1`, is overflow.

Unary condition tests include `-e` exists, `-f` regular file, `-d` directory, `-z` empty string,
`-n` nonempty string, `-s` nonempty file, `-L` symbolic link, and `-x` executable. Comparison
operators are `==`, `!=`, `<`, `<=`, `>`, and `>=`; their operand interpretation is numeric for
valid supported numeric forms and otherwise lexical as defined by the implementation contract.
Do not rely on locale-sensitive ordering.

## Utilities and resolution

An executable found on the effective script `PATH` takes precedence over a fallback utility,
except for language builtins that are always interpreted in-process. Resolve a candidate once
from script cwd and PATH and launch that absolute path. Unset/empty PATH and empty PATH entries
search nothing; relative entries are cwd-relative. On Windows, suffix lookup uses PATHEXT
with `.COM;.EXE;.BAT;.CMD` when absent or empty. Only a bare-name resolution miss permits
fallback. An explicit path miss is status `127`; a denied target or an unrecognized executable
format is `126`. Failure after a successful launch never triggers a fallback.

The portable fallback profiles are intentionally subsets, not GNU/POSIX promises:

| Utility | Supported profile |
| --- | --- |
| `echo` | `-n`, `-e`, `-E`, combined options and documented common escapes |
| `print` | `-n`, `-r`, `--` |
| `printf` | Repeated format, widths/precision, common string, integer, and floating conversions |
| `cat` | Files, stdin `-`, pipes, numbering, squeeze-blank, and end markers |
| `which` | `-a`, `-s`, `--`; script `PATH` and Windows `PATHEXT` |
| `mkdir` | Directories and `-p`; no portable mode-bit option |
| `sleep` | One nonnegative decimal seconds operand or integral `ms` operand; observes runner timeout |
| `rm` | `-r`/`-R`, `-f`, `-rf`; refuses filesystem root and does not traverse symlinks |
| `cp` | `-r`/`-R`; no symlink traversal and refuses self-copy |
| `mv` | `-f` replaces a file; rename semantics, without copy-on-cross-filesystem fallback |
| `touch` | Create or update modification time without truncating existing contents |

`sleep`, `rm`, `cp`, `mv` and `touch` accept `--` to end option parsing. Unsupported options
are rejected before file effects. `cp` and `mv` use the source basename under an existing
destination directory. Filesystem utilities resolve relative paths from script cwd. They do
not provide filesystem confinement or protection against concurrent path replacement.

## Resource limits and errors

The runner applies a total loop-iteration budget and a script-wide monotonic timeout. The timeout
budget is shared across subprocess execution, sleeps, reads, and directory walks; it is not reset
for nested scripts. The defaults are 100,000 loop body entries (including nested loops and
`continue`) and 300 seconds. A loop budget of zero allows no body entries. Parsing is bounded by
1 MiB of UTF-8 source, 65,536 tokens per script, 100,000 AST nodes, and 64 combined nesting
levels. Parameter expansion allows at most 64 nested references. A pipeline has at most 64
stages. Exceeding a budget is a runtime or parse error, never a catchable status. The deadline
is checked around filesystem calls but cannot forcibly interrupt a synchronous kernel operation
or an application hook. A runner is not a sandbox.

`max_output_bytes` limits captured final stdout and stderr only. It must not truncate pipeline input,
process-substitution transport, or output redirected to a file. Materialized intermediate
values have a separate 16 MiB limit and produce an explicit error rather than truncated input.
Errors can follow effects that have already occurred; the runner does not promise rollback.
Debug formatting and default diagnostics do not expose environment values or raw sensitive paths.

## Conformance

[`vrun_conformance.json`](../tests/fixtures/vrun_conformance.json) contains portable examples.
Each case starts with a fresh working directory and empty PATH, unless it declares an override.
`files` supplies initial text files; `expect_files` checks final bytes. A fixture with
`platform: "unix"` may name initialized files in `executables` to mark them executable.
`stdout`, `stderr`, and
`status` default to empty streams and zero. `error` names the expected failure category for a
case that does not produce a result.

## Explicit exclusions

There are no user-defined functions, modules, REPL, background jobs, arbitrary shell evaluation,
recursive `**` globs, or general GNU utility compatibility. `$?`, Go templates, and Sprig functions
are not part of the language. Scripts needing those facilities should use a real shell or another
runtime deliberately.
