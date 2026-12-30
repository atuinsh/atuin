use std::convert::Infallible;
use std::io::{self, Read};
use std::str::FromStr;
use std::sync::Arc;

use atuin_client::record::sqlite_store::SqliteStore;
use atuin_client::settings::Settings;
use atuin_common::env::var_nonempty;
use clap::{Args, Subcommand};
use eyre::{Context, Result, bail};
use secrecy::zeroize::Zeroizing;
use secrecy::{ExposeSecret, SecretString};
use tracing::instrument;

use crate::i18n::fl;

pub mod change_password;
pub mod delete;
pub mod link;
pub mod login;
pub mod logout;
pub mod register;
mod reset_store;

const PASSWORD_ENV: &str = "ATUIN_PASSWORD";

/// The value of a flag that takes a secret: the secret itself, or `-` to read it from stdin.
#[derive(Clone, Debug)]
pub enum SecretArg {
    Stdin,
    Value(SecretString),
}

impl FromStr for SecretArg {
    type Err = Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "-" => Self::Stdin,
            secret => Self::Value(secret.into()),
        })
    }
}

impl SecretArg {
    /// Get the secret, reading `stdin` to its end and dropping the trailing newline if the flag was
    /// `-`.
    pub fn read(&self, mut stdin: impl Read) -> io::Result<SecretString> {
        match self {
            Self::Value(secret) => Ok(secret.clone()),
            Self::Stdin => {
                let mut buf = Zeroizing::new(String::new());
                stdin.read_to_string(&mut buf)?;
                Ok(buf.trim_end_matches(['\r', '\n']).into())
            }
        }
    }

    /// [`Self::read`] the password in `arg`, falling back to `ATUIN_PASSWORD`, if set.
    pub fn resolve_password(arg: Option<&Self>, stdin: impl Read) -> Result<Option<SecretString>> {
        let Some(arg) = arg else {
            return Ok(var_nonempty(PASSWORD_ENV)
                .and_then(|password| password.into_string().ok())
                .map(SecretString::from));
        };

        arg.read(stdin).map(Some).context(fl!("account-password-stdin-failed"))
    }
}

/// A password that a command is about to set, typed twice so that a typo can't lock the user
/// out.
#[derive(Clone, Copy, Debug)]
enum NewPassword {
    /// The password of the account that `atuin register` creates.
    Register,
    /// The password that `atuin account change-password` replaces the current one with.
    Change,
}

impl NewPassword {
    /// Prompt on the tty for the password, then again for its confirmation.
    fn read(self) -> Result<SecretString> {
        let (prompt, repeat_prompt) = match self {
            Self::Register => (fl!("prompt-password"), fl!("prompt-repeat-password")),
            Self::Change => (fl!("prompt-new-password"), fl!("prompt-repeat-new-password")),
        };
        let password = login::read_secret(&prompt);
        let repeated = login::read_secret(&repeat_prompt);
        Self::confirmed(password, &repeated)
    }

    fn confirmed(password: SecretString, repeated: &SecretString) -> Result<SecretString> {
        if password.expose_secret() != repeated.expose_secret() {
            bail!(fl!("account-passwords-differ"));
        }
        Ok(password)
    }
}

#[derive(Args, Debug)]
pub struct Cmd {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    #[command(about = fl!("cmd-login"))]
    Login(login::Cmd),

    #[command(about = fl!("cmd-account-register"))]
    Register(register::Cmd),

    #[command(about = fl!("cmd-logout"))]
    Logout,

    #[command(about = fl!("cmd-account-delete"))]
    Delete(delete::Cmd),

    #[command(about = fl!("cmd-account-change-password"))]
    ChangePassword(change_password::Cmd),

    #[command(about = fl!("cmd-account-link"))]
    Link,
}

impl Cmd {
    #[instrument(level = "trace", skip_all, err(level = "debug"))]
    pub async fn run(self, settings: &Arc<Settings>, store: SqliteStore) -> Result<()> {
        match self.command {
            Commands::Login(l) => l.run(settings, &store).await,
            Commands::Register(r) => r.run(settings, &store).await,
            Commands::Logout => logout::run(settings).await,
            Commands::Delete(d) => d.run(settings).await,
            Commands::ChangePassword(c) => c.run(settings).await,
            Commands::Link => link::run(settings).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use secrecy::ExposeSecret;

    use super::*;

    #[rstest]
    #[case::value("hunter2", "stdin", "hunter2")]
    #[case::stdin("-", "hunter2\n", "hunter2")]
    #[case::stdin_crlf("-", "hunter2\r\n", "hunter2")]
    #[case::stdin_keeps_inner_whitespace("-", " hunter 2\n", " hunter 2")]
    fn read_takes_value_or_stdin(#[case] arg: &str, #[case] stdin: &str, #[case] expected: &str) {
        let arg: SecretArg = arg.parse().unwrap();
        assert_eq!(arg.read(stdin.as_bytes()).unwrap().expose_secret(), expected);
    }

    #[rstest]
    #[case::identical("hunter2", "hunter2", Some("hunter2"))]
    #[case::typo("hunter2", "hunter3", None)]
    #[case::different_case("hunter2", "Hunter2", None)]
    #[case::trailing_space("hunter2", "hunter2 ", None)]
    fn new_password_is_confirmed_only_by_an_identical_entry(
        #[case] password: &str,
        #[case] repeated: &str,
        #[case] expected: Option<&str>,
    ) {
        let confirmed = NewPassword::confirmed(password.into(), &repeated.into()).ok();
        assert_eq!(confirmed.as_ref().map(ExposeSecret::expose_secret), expected);
    }
}
