//! Portable command script parser and runner (`.vrun`).
//!
//! Scripts run directly through [`neotales_exec`] without invoking an external shell. They
//! support environment assignments (`export`, `unset`), loading `.env` files (`dotenv`),
//! directory and control builtins (`cd`, `pwd`, `pushd`, `popd`, `exit`), portable fallback
//! utilities (`echo`, `cat`, `print`, `printf`, `which`, `mkdir`), pipelines (`|`),
//! short-circuiting boolean chains (`&&`, `||`), parenthesized subshell groups `( ... )`,
//! `if`/`elseif`/`else` conditionals, `try { ... } catch ... { ... }` exit-code handling,
//! `switch` / `case` / `default` matching with `fallthrough`, `break`, and `return`,
//! `$( ... )` command substitution, file and stderr redirections (`>`, `>>`, `2>`,
//! `2>>`, `<`), `< (command)` process-substitution input, and Go template pre-rendering via
//! `neotales-gotmpl` with `neotales-sprig` helpers. `;` separates statements on one line.
#![doc = include_str!("../README.md")]

mod ast;
mod builtins;
mod error;
mod lexer;
mod parser;
mod path;
mod runner;
mod template;

pub use ast::{
    CatchArm, CommandExpr, CompareOp, Condition, IfBranch, IfExpr, List, ListOp, Node, Pipeline,
    Redirect, Script, SwitchArm, SwitchExpr, TestOp, TryExpr, Word, WordPart,
};
pub use error::Error;
pub use neotales_args::{ArgValue, Args, ParsedArgs, parse as parse_args, split as split_args};
pub use neotales_gotmpl::Value;
pub use runner::{DEFAULT_EXTENSION, Runner, ScriptOutput};
