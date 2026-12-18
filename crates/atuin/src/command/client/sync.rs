use std::sync::Arc;

use atuin_client::record::sync::{ClientSource, SyncError, SyncOutcome, SyncSession};
use atuin_client::settings::{Settings, SyncMode};
use atuin_client::stores::Stores;
use atuin_common::encryption::paseto_v4;
use atuin_common::userio;
use clap::Subcommand;
use clap_couture::Couture;
use eyre::{Result, WrapErr};
use tracing::instrument;

mod status;

use crate::command::client::account;
#[cfg(feature = "daemon")]
use crate::command::client::daemon;
use crate::i18n::fl;

#[derive(Subcommand, Debug, Couture)]
#[command(infer_subcommands = true)]
#[couture(inherit = ["sync", "advanced"])]
pub enum Cmd {
    #[command(about = fl!("cmd-sync"))]
    #[couture(category = "sync")]
    Sync {
        #[arg(long, short, help = fl!("arg-sync-force"))]
        force: bool,
    },

    #[command(about = fl!("cmd-login"))]
    #[couture(category = "sync")]
    Login(account::login::Cmd),

    #[command(about = fl!("cmd-logout"))]
    #[couture(category = "sync")]
    Logout,

    #[command(about = fl!("cmd-register"))]
    #[couture(category = "sync")]
    Register(account::register::Cmd),

    #[command(about = fl!("cmd-key"))]
    #[couture(category = "advanced")]
    Key {
        #[arg(long, help = fl!("arg-key-base64"))]
        base64: bool,
    },

    #[command(about = fl!("cmd-status"))]
    #[couture(category = "sync")]
    Status,
}

impl Cmd {
    #[instrument(level = "trace", skip_all, err(level = "debug"))]
    pub async fn run(self, settings: &Arc<Settings>) -> Result<()> {
        match self {
            Self::Sync { force } => Box::pin(run(settings, force)).await,
            Self::Login(l) => l.run(settings).await,
            Self::Logout => account::logout::run(settings).await,
            Self::Register(r) => r.run(settings).await,
            Self::Status => status::run(settings).await,
            Self::Key { base64 } => {
                let key = paseto_v4::Key::try_load_from_path(&settings.key_path)
                    .wrap_err(fl!("sync-key-load-failed"))?;

                if base64 {
                    println!("{}", key.encode().dangerously_leak_secret());
                } else {
                    println!("{}", key.try_mnemonic().context(fl!("sync-key-invalid"))?);
                }
                Ok(())
            }
        }
    }
}

#[instrument(level = "trace", skip_all, fields(force), err(level = "debug"))]
async fn run(settings: &Arc<Settings>, force: bool) -> Result<()> {
    if settings.sync.mode == SyncMode::Off {
        return Err(SyncError::Disabled.into());
    }

    let encryption_key = paseto_v4::Key::try_load_from_path(&settings.key_path)
        .context("could not load encryption key")?;
    let stores = Stores::open(settings).await?;

    let session = SyncSession::builder()
        .store(stores.record_store().clone())
        .client_source(ClientSource::FromSettings {
            settings,
            caps: None,
        })
        .build()
        .connect()
        .await?;

    let keyed = session.keyed(&encryption_key);
    let outcome =
        sync_and_notify(settings, async |outcome| Ok(keyed.sync_into(outcome).await?)).await?;

    userio::log::info!(
        "sync-up-down",
        uploaded = outcome.uploaded,
        downloaded = outcome.downloaded.len()
    );

    // As the daemon and the shell's auto sync do, so `atuin status` says when it last synced.
    settings.save_sync_time().await?;

    let count = stores.history_db().history_count(true).await?;
    userio::log::info!("sync-complete", count = count, force = force.to_string());

    Ok(())
}

/// Runs `sync` and then tells a running daemon to rebuild its search index if `sync` changed local
/// records.
///
/// The daemon is told even if `sync` fails, because the records that `sync` stored before failing
/// stay stored. Returns the outcome of `sync`, or the error of `sync`.
pub(super) async fn sync_and_notify(
    settings: &Settings,
    sync: impl AsyncFnOnce(&mut SyncOutcome) -> Result<()>,
) -> Result<SyncOutcome> {
    let mut outcome = SyncOutcome::default();
    let result = sync(&mut outcome).await;
    if !outcome.downloaded.is_empty() || !outcome.history_changes.is_empty() {
        notify_daemon_search_index(settings).await;
    }
    result.map(|()| outcome)
}

/// Tells a running daemon to rebuild its search index so that changes to live history are
/// immediately reflected in search results.
#[cfg_attr(not(feature = "daemon"), allow(unused_variables, clippy::unused_async))]
async fn notify_daemon_search_index(settings: &Settings) {
    #[cfg(feature = "daemon")]
    if settings.daemon.enabled
        && let Err(e) = daemon::rebuild_search_index(settings).await
    {
        userio::log::warn!("sync-rebuild-search-index-failed", error = e.to_string());
    }
}
