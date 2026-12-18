//! Replacing the encryption key file.

use atuin_client::key_file;
use atuin_client::record::sqlite_store::SqliteStore;
use atuin_client::settings::Settings;
use atuin_common::encryption::paseto_v4;
#[cfg(feature = "daemon")]
use atuin_daemon::service::ActiveService;
use eyre::Result;

#[cfg(feature = "daemon")]
use crate::i18n::fl;

/// Whether this command stopped a running daemon before replacing the key file.
#[cfg(feature = "daemon")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DaemonState {
    StoppedByUs,
    NotStopped,
}

/// Replaces the encryption key file at `settings.key_path` with `key` and clears `wrong_key` rows.
///
/// A running Atuin daemon is stopped before changing the key file and restarted afterwards so that
/// the daemon loads the new key. Fails without changing the key file if legacy records that the
/// current key can read are still waiting to be migrated.
pub async fn replace_key(
    settings: &Settings,
    store: &SqliteStore,
    key: &paseto_v4::Key,
) -> Result<()> {
    run_with_daemon_stopped(settings, async || {
        key_file::replace_key(settings, store, key).await?;
        Ok(())
    })
    .await
}

async fn run_with_daemon_stopped<F>(settings: &Settings, action: F) -> Result<()>
where
    F: AsyncFnOnce() -> Result<()>,
{
    #[cfg(not(feature = "daemon"))]
    let _ = settings;

    #[cfg(feature = "daemon")]
    let daemon_state = stop_daemon_if_running(settings).await;

    let result = action().await;

    #[cfg(feature = "daemon")]
    restart_daemon_if_needed(settings, daemon_state).await;

    result
}

#[cfg(feature = "daemon")]
async fn stop_daemon_if_running(settings: &Settings) -> DaemonState {
    // The daemon holds the encryption key in memory, so stop the daemon before replacing the key
    // file and start the daemon again afterwards. A daemon that systemd or launchd manages cannot
    // be stopped from here and is restarted after the new key is written. A daemon can also be
    // running when `daemon.enabled` is false, such as when `atuin threads` started the daemon.
    match ActiveService::find(settings).await {
        Ok(Some(daemon)) => {
            if daemon.stop().await.is_ok() {
                DaemonState::StoppedByUs
            } else {
                DaemonState::NotStopped
            }
        }
        _ => DaemonState::NotStopped,
    }
}

#[cfg(feature = "daemon")]
async fn restart_daemon_if_needed(settings: &Settings, daemon_state: DaemonState) {
    if let Err(err) = start_daemon(settings, daemon_state).await {
        eprintln!("{}", fl!("login-daemon-start-failed", error = format!("{err:#}")));
    }
}

/// Starts the daemon on the new key if this command stopped the daemon, or restarts a daemon that
/// is still running on the previous key.
#[cfg(feature = "daemon")]
async fn start_daemon(settings: &Settings, daemon_state: DaemonState) -> Result<()> {
    let running = ActiveService::find(settings).await?;
    if running.is_none() && daemon_state == DaemonState::NotStopped {
        return Ok(());
    }

    println!("{}", fl!("login-starting-daemon"));
    if let Some(daemon) = running {
        daemon.restart().await?;
    } else {
        ActiveService::find_or_spawn(settings).await?;
    }
    Ok(())
}
