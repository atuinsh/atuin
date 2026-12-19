#![warn(clippy::pedantic, clippy::nursery)]
#![allow(clippy::use_self, clippy::missing_const_for_fn)] // not 100% reliable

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

impl Atuin {
    fn run(self) -> Result<()> {
        self.atuin.run()
    }
}

fn main() -> Result<(), CliError> {
    // Restore the default SIGPIPE disposition on Unix so a write to a closed
    // pipe terminates the CLI like other Unix tools instead of panicking in
    // `println!`. Setting it once here covers every output site in the binary
    // (atuinsh/atuin#4645; the per-command fix in #4647 was asked to be total).
    #[cfg(unix)]
    // SAFETY: this runs at the very start of `main`, before any output or
    // other user code; changing the process-local SIGPIPE disposition to the
    // default is the standard CLI behavior and cannot affect other threads.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }

    Ok(Atuin::couture_parse().run()?)
}
