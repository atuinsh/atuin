use std::sync::Arc;

use atuin_client::settings::Settings;
use atuin_client::stores::Stores;
use atuin_common::time::TimestampExt as _;
use atuin_common::userio;
use atuin_domain::record::RecordSeriesKey;
use clap::Subcommand;
use eyre::Result;
use itertools::Itertools;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use tracing::instrument;

#[cfg(feature = "daemon")]
use crate::command::client::daemon;
use crate::i18n::fl;

#[cfg(feature = "sync")]
mod push;

#[cfg(feature = "sync")]
mod pull;

mod purge;
mod rebuild;
mod rekey;
mod verify;

#[derive(Subcommand, Debug)]
#[command(infer_subcommands = true)]
pub enum Cmd {
    #[command(about = fl!("cmd-store-status"))]
    Status,

    #[command(about = fl!("cmd-store-rebuild"))]
    Rebuild(rebuild::Rebuild),

    #[command(about = fl!("cmd-store-rekey"))]
    Rekey(rekey::Rekey),

    #[command(about = fl!("cmd-store-compact"))]
    Compact,

    #[command(about = fl!("cmd-store-purge"))]
    Purge(purge::Purge),

    #[command(about = fl!("cmd-store-verify"))]
    Verify(verify::Verify),

    #[command(about = fl!("cmd-store-push"))]
    #[cfg(feature = "sync")]
    Push(push::Push),

    #[command(about = fl!("cmd-store-pull"))]
    #[cfg(feature = "sync")]
    Pull(pull::Pull),
}

/// Rebuilds the derived threads tables from canonical `thread_messages` rows.
///
/// Routes through the daemon when `settings.daemon.enabled` is true; otherwise rebuilds locally
/// against `stores`.
#[cfg(feature = "ai")]
async fn reset_ai_sessions(settings: &Settings, stores: &Stores) -> Result<()> {
    use eyre::WrapErr as _;

    #[cfg(feature = "daemon")]
    if settings.daemon.enabled {
        daemon::rebuild_ai_sessions(settings)
            .await
            .wrap_err("the daemon could not rebuild the threads index")?;
        userio::log::info!("store-rebuild-threads-done");
        return Ok(());
    }

    #[cfg(not(feature = "daemon"))]
    let _ = settings;

    stores.threads()?.rebuild_derived().await.wrap_err("could not rebuild the threads index")?;
    userio::log::info!("store-rebuild-threads-done");
    Ok(())
}

impl Cmd {
    #[instrument(level = "trace", skip_all, err(level = "debug"))]
    pub async fn run(&self, settings: &Arc<Settings>, stores: &Stores) -> Result<()> {
        let store = stores.record_store();
        match self {
            Self::Status => self.status(stores).await,
            Self::Rebuild(rebuild) => rebuild.run(settings, stores).await,
            Self::Rekey(rekey) => rekey.run(settings, store).await,
            Self::Compact => {
                // Route through the daemon when the daemon is enabled so that the active writer
                // vacuums and checkpoints the store cleanly.
                #[cfg(feature = "daemon")]
                if settings.daemon.enabled {
                    daemon::compact_store(settings).await?;
                } else {
                    store.compact().await?;
                }
                #[cfg(not(feature = "daemon"))]
                store.compact().await?;

                userio::log::info!("store-compact-done");
                Ok(())
            }
            Self::Verify(verify) => verify.run(store).await,
            Self::Purge(purge) => purge.run(store).await,

            #[cfg(feature = "sync")]
            Self::Push(push) => push.run(settings, stores).await,

            #[cfg(feature = "sync")]
            Self::Pull(pull) => pull.run(settings, stores).await,
        }
    }

    pub async fn status(&self, stores: &Stores) -> Result<()> {
        let store = stores.record_store();
        let host_id = stores.host_id();
        let tz = TimeZone::system();

        let status = store.status().await?;

        // TODO: should probs build some data structure and then pretty-print it or smth
        for (host, st) in status.hosts.iter().sorted_by_key(|(h, _)| *h) {
            let host_string = if host == &host_id {
                format!("host: {} <- CURRENT HOST", host.0.as_hyphenated())
            } else {
                format!("host: {}", host.0.as_hyphenated())
            };

            println!("{host_string}");

            for (tag, idx) in st.iter().sorted_by_key(|(tag, _)| *tag) {
                println!("\tstore: {tag}");

                let series = RecordSeriesKey::new(*host, tag.clone());
                let first = store.first_meta(&series).await?;
                let last = store.last_meta(&series).await?;

                println!("\t\tidx: {idx}");

                if let Some(first) = first {
                    println!("\t\tfirst: {}", first.id.0.as_hyphenated());

                    let time = Timestamp::from_unix_nanos_u64(first.timestamp)
                        .to_zoned_datetime(tz.clone());
                    let time = time.strftime("%Y-%m-%d %H:%M:%S%.f %:z");
                    println!("\t\t\tcreated: {time}");
                }

                if let Some(last) = last {
                    println!("\t\tlast: {}", last.id.0.as_hyphenated());

                    let time = Timestamp::from_unix_nanos_u64(last.timestamp)
                        .to_zoned_datetime(tz.clone());
                    let time = time.strftime("%Y-%m-%d %H:%M:%S%.f %:z");
                    println!("\t\t\tcreated: {time}");
                }
            }

            println!();
        }

        let skipped = store.skipped_counts().await?;
        println!(
            "{}",
            fl!(
                "store-status-skipped",
                wrong_key = skipped.wrong_key,
                corrupt = skipped.corrupt,
                unknown_version = skipped.unknown_version
            )
        );

        Ok(())
    }
}
