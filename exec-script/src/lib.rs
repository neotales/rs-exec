//! Portable command script parser and runner (`.vrun`).
//!
//! Scripts run directly through [`neotales_exec`] without invoking an external shell. They
//! support environment assignments (`export`), loading `.env` files (`dotenv`), pipelines (`|`),
//! short-circuiting boolean chains (`&&`, `||`), parenthesized subshell groups `( ... )`, file
//! redirections (`>`, `>>`, `<`), `< (command)` process-substitution input, and Go template
//! pre-rendering via `neotales-gotmpl` with `neotales-sprig` helpers.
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
    CommandExpr, CompareOp, Condition, IfBranch, IfExpr, List, ListOp, Node, Pipeline, Redirect,
    Script, TestOp, Word, WordPart,
};
pub use error::Error;
pub use neotales_args::{ArgValue, Args, ParsedArgs, parse as parse_args, split as split_args};
pub use neotales_gotmpl::Value;
pub use runner::{DEFAULT_EXTENSION, Runner, ScriptOutput};
