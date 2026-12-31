#![warn(clippy::pedantic, clippy::nursery)]
#![allow(clippy::use_self, clippy::missing_const_for_fn)] // not 100% reliable
#![allow(clippy::assert_is_empty, reason = "comparing with a typed empty array is harder to read")]

use atuin_common::panic::ExitOnClosedStdout;
use clap::Parser;
use clap::builder::Styles;
use clap::builder::styling::{AnsiColor, Effects};
use clap_couture::{Couture, CoutureParser};
use command::AtuinCmd;
use eyre::Result;
#[cfg(feature = "client")]
use eyre::WrapErr as _;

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

impl Atuin {
    fn run(self) -> Result<()> {
        self.atuin.run()
    }
}

fn main() -> Result<(), CliError> {
    ExitOnClosedStdout::install();
    #[cfg(feature = "client")]
    atuin_client::tui::reply::Opener::adopt_environment()
        .wrap_err("could not take on the environment of the shell that opened this pane")?;
    Ok(Atuin::couture_parse().run()?)
}
