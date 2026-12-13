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
//! `2>>`, `<`), and `< (command)` process-substitution input. `;` separates statements on one line.
#![doc = include_str!("../README.md")]

mod arithmetic;
mod ast;
mod builtins;
mod error;
mod lexer;
mod parser;
mod path;
mod runner;
mod transport;

pub use arithmetic::{Arithmetic, ArithmeticError, ArithmeticErrorKind, Span};
pub use ast::{
    Block, CatchArm, CommandExpr, CompareOp, Condition, ForExpr, ForSource, IfBranch, IfExpr, List,
    ListOp, Node, Pipeline, Redirect, Script, SwitchArm, SwitchExpr, TestOp, TryExpr, WhileExpr,
    Word, WordPart,
};
pub use error::Error;
pub use runner::{DEFAULT_EXTENSION, Runner, ScriptOutput};

const _: fn() = || {
    fn check<T: Send + Sync + std::fmt::Debug>() {}
    check::<Script>();
    check::<Runner>();
    check::<ScriptOutput>();
    check::<Error>();
};
