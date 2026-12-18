use atuin_client::stores::Stores;
use clap::Subcommand;
use eyre::Result;
use tracing::instrument;

mod alias;
mod var;

#[derive(Subcommand, Debug)]
#[command(infer_subcommands = true)]
pub enum Cmd {
    /// List legacy shell aliases synced with Atuin
    #[command(subcommand)]
    Alias(alias::Cmd),

    /// List legacy shell and environment variables synced with Atuin
    #[command(subcommand)]
    Var(var::Cmd),
}

impl Cmd {
    #[instrument(level = "trace", skip_all, err(level = "debug"))]
    pub async fn run(self, stores: &Stores) -> Result<()> {
        match self {
            Self::Alias(cmd) => cmd.run(&stores.aliases().await?).await,
            Self::Var(cmd) => cmd.run(&stores.vars().await?).await,
        }
    }
}
