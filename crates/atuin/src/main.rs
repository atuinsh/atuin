#![warn(clippy::pedantic, clippy::nursery)]
#![allow(clippy::use_self, clippy::missing_const_for_fn)] // not 100% reliable
#![allow(clippy::assert_is_empty, reason = "comparing with a typed empty array is harder to read")]

use clap::Parser;
use clap::builder::Styles;
use clap::builder::styling::{AnsiColor, Effects};
use clap_couture::{Couture, CoutureParser};
use command::AtuinCmd;
use eyre::Result;

use crate::error::CliError;
use crate::i18n::fl;

mod command;
mod error;
mod i18n;
pub(crate) mod logs;
#[cfg(feature = "client")]
pub(crate) mod shell;

#[cfg(feature = "sync")]
mod sync;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const SHA: &str = env!("GIT_HASH");

const LONG_VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (", env!("GIT_HASH"), ")");

const STYLES: Styles = Styles::styled()
    .header(AnsiColor::Yellow.on_default().effects(Effects::BOLD))
    .usage(AnsiColor::Green.on_default().effects(Effects::BOLD))
    .literal(AnsiColor::Green.on_default().effects(Effects::BOLD))
    .placeholder(AnsiColor::Green.on_default());

#[derive(Parser, Couture)]
#[command(
    author = "Ellie Huxtable <ellie@atuin.sh>",
    version = VERSION,
    long_version = LONG_VERSION,
    styles = STYLES,
    about = fl!("cmd-atuin"),
)]
struct Atuin {
    #[command(subcommand)]
    atuin: AtuinCmd,
}

fn main() -> Result<(), CliError> {
    // The shells run plumbing at every start and around every command, and building the full
    // command tree takes about 0.5 ms.
    let cmd =
        AtuinCmd::plumbing(std::env::args_os()).unwrap_or_else(|| Atuin::couture_parse().atuin);
    Ok(cmd.run()?)
}
