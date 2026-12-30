use clap::{CommandFactory, Parser, ValueEnum};
use clap_complete::{Generator, Shell, generate, generate_to};
use clap_complete_nushell::Nushell;
use eyre::Result;

use crate::i18n::fl;

// clap put nushell completions into a separate package due to the maintainers
// being a little less committed to support them.
// This means we have to do a tiny bit of legwork to combine these completions
// into one command.
#[derive(Debug, Clone, ValueEnum)]
#[value(rename_all = "lower")]
pub enum GenShell {
    Bash,
    Elvish,
    Fish,
    Nushell,
    PowerShell,
    Zsh,
}

impl Generator for GenShell {
    fn file_name(&self, name: &str) -> String {
        match self {
            // clap_complete
            Self::Bash => Shell::Bash.file_name(name),
            Self::Elvish => Shell::Elvish.file_name(name),
            Self::Fish => Shell::Fish.file_name(name),
            Self::PowerShell => Shell::PowerShell.file_name(name),
            Self::Zsh => Shell::Zsh.file_name(name),

            // clap_complete_nushell
            Self::Nushell => Nushell.file_name(name),
        }
    }

    fn generate(&self, cmd: &clap::Command, buf: &mut dyn std::io::prelude::Write) {
        match self {
            // clap_complete
            Self::Bash => Shell::Bash.generate(cmd, buf),
            Self::Elvish => Shell::Elvish.generate(cmd, buf),
            Self::Fish => Shell::Fish.generate(cmd, buf),
            Self::PowerShell => Shell::PowerShell.generate(cmd, buf),
            Self::Zsh => Shell::Zsh.generate(cmd, buf),

            // clap_complete_nushell
            Self::Nushell => Nushell.generate(cmd, buf),
        }
    }
}

#[derive(Debug, Parser)]
pub struct Cmd {
    #[arg(long, short, help = fl!("arg-gen-completions-shell"))]
    shell: GenShell,

    #[arg(long, short, help = fl!("arg-gen-completions-out-dir"))]
    out_dir: Option<String>,
}

impl Cmd {
    pub fn run(self) -> Result<()> {
        let Cmd { shell, out_dir } = self;

        let mut cli = crate::Atuin::command();

        if let Some(out_dir) = out_dir {
            // Completions are public. Under the owner-only umask `AtuinCmd::run` installs,
            // a shared completions directory would come out unreadable to everyone else.
            #[cfg(unix)]
            if let Some(umask) = atuin_common::os::umask::Umask::original() {
                umask.install();
            }
            fs_err::create_dir_all(&out_dir)?;
            generate_to(shell, &mut cli, env!("CARGO_PKG_NAME"), &out_dir)?;
        } else {
            // `generate` panics if it can't write, so it gets a buffer.
            let mut script = Vec::new();
            generate(shell, &mut cli, env!("CARGO_PKG_NAME"), &mut script);
            print!("{}", String::from_utf8(script)?);
        }

        Ok(())
    }
}
