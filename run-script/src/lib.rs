//! Build [`neotales_exec::Command`] values for script runtimes.
//!
//! Every module has the same four constructors: [`bash::new`] for a bare runtime with arguments,
//! [`bash::file`] for a script path, [`bash::inline`] for source text, and [`bash::script`] for a
//! string that may be either. `new` returns a raw command; all script constructors return
//! `io::Result<Command>`. The caller can then set the working directory and environment.
//!
//! [`bash`], [`brush`], [`sh`], [`zsh`], [`powershell`], [`pwsh`], [`cmd`], and [`deno`] also
//! have `file_with_shell_args` and `inline_with_shell_args`, which replace the default flag prefix
//! and keep the rest of the argument shape.
//!
//! [`golang`], [`dotnet`], [`uv`], [`php`], [`fish`], [`nushell`], [`dart`], [`r`], [`tcl`],
//! [`lua`], and PowerShell write inline source to a private file. The command owns the file and its
//! private directory.
//!
//! The runtime is resolved through [`neotales_exec::find`] on first use. When it is not installed,
//! the command carries the bare name (`bash`, `brush`, `node`, `go`) and the spawn reports the
//! missing program.
#![doc = include_str!("../README.md")]

pub mod awk;
pub mod bash;
pub mod brush;
pub mod bun;
pub mod cmd;
mod common;
pub mod dart;
pub mod deno;
pub mod dotnet;
pub mod elixir;
pub mod fish;
pub mod golang;
pub mod groovy;
pub mod julia;
pub mod lua;
pub mod node;
pub mod nushell;
pub mod perl;
pub mod php;
pub mod powershell;
pub mod pwsh;
pub mod python;
pub mod r;
pub mod racket;
pub mod ruby;
pub mod sh;
pub mod tcl;
pub mod uv;
pub mod zsh;
