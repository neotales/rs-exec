//! Run external commands and pipelines without a shell, and find the executables to run.
//!
//! [`Command`] is owned and chainable: each builder returns the command, and nothing starts until
//! [`Command::output`], [`Command::exec`], [`Command::run`], [`Command::quiet`],
//! [`Command::spawn`], or [`Command::status`] is called. [`Pipeline`] wires each stage's stdout
//! to the next stage's stdin and starts every stage before waiting for any of them, so a full pipe
//! buffer cannot deadlock the chain.
//!
//! Quoting is the only parsing this crate does, through [`neotales_args::split()`]; there is no shell
//! behind [`Command::parse`], so `$HOME`, `$(...)` and `|` are ordinary text.
//!
//! [`find`], [`which`], [`which_first`], and [`which_all`] locate executables for a caller that
//! needs the path, [`Command::try_into_std_for_spawn`] converts a command for direct
//! `std::process` spawning (logging hooks fire once at conversion, not at the eventual
//! spawn), and [`add_logger`] installs a hook that fires once per execution, immediately
//! before it starts, returning a [`LoggerHandle`] whose [`LoggerHandle::detach`] method stops it
//! from intercepting future calls.
#![doc = include_str!("../README.md")]

mod command;
mod defaults;
mod error;
mod executables;
mod finder;
mod log;
mod output;
mod pipeline;

pub use command::PreparedSpawn;
pub use command::{Command, CommandArgs, CommandEnvs};
pub use defaults::{CommandDefaults, OutputLimitPolicy, defaults, reset_defaults, set_defaults};
pub use error::{Error, OutputStream, UnsupportedConversion};
pub use executables::{Executable, find, register};
pub use finder::{WhichOptions, which, which_all, which_first};
pub use log::{CommandView, LoggerHandle, add_logger};
pub use output::{Output, Stage};
pub use pipeline::{MAX_SINK_STREAMS, Pipeline};
