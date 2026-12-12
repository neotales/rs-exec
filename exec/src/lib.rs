//! Run external commands and pipelines without a shell, and find the executables to run.
//!
//! [`Command`] is owned and chainable: each builder returns the command, and nothing starts until
//! [`Command::output`], [`Command::exec`], [`Command::run`], [`Command::quiet`],
//! [`Command::spawn`], or [`Command::status`] is called. [`Pipeline`] wires each stage's stdout
//! to the next stage's stdin and starts every stage before waiting for any of them, so a full pipe
//! buffer cannot deadlock the chain.
//!
//! Quoting is the only parsing this crate does, through [`neotales_args::try_split()`]; there is no shell
//! behind [`Command::parse`], so `$HOME`, `$(...)` and `|` are ordinary text.
//!
//! [`find`], [`which`], [`which_first`], and [`which_all`] locate executables for a caller that
//! needs the path, and [`add_logger`] installs a hook that fires once per process, immediately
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
mod supervisor;

pub use command::{Command, CommandArgs, CommandEnvs};
pub use defaults::{CommandDefaults, OutputLimitPolicy, defaults, reset_defaults, set_defaults};
pub use error::{Error, OutputStream};
pub use executables::{Executable, find, register, register_if_absent};
pub use finder::{ResolveError, WhichOptions, resolve_executable, which, which_all, which_first};
pub use log::{CommandView, LoggerHandle, add_logger};
pub use output::{Output, Stage};
pub use pipeline::Pipeline;

const _: () = {
    const fn assert_traits<T: Send + Sync + std::fmt::Debug>() {}
    assert_traits::<Command>();
    assert_traits::<CommandArgs<'_>>();
    assert_traits::<CommandEnvs<'_>>();
    assert_traits::<CommandDefaults>();
    assert_traits::<OutputLimitPolicy>();
    assert_traits::<Pipeline>();
    assert_traits::<Output>();
    assert_traits::<Stage<'_>>();
    assert_traits::<Error>();
    assert_traits::<OutputStream>();
    assert_traits::<ResolveError>();
    assert_traits::<WhichOptions>();
    assert_traits::<Executable>();
    assert_traits::<CommandView>();
    assert_traits::<LoggerHandle>();
};
