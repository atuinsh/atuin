use std::num::NonZeroU64;
use std::sync::Arc;

use atuin_client::record::sync::{
    ClientSource, ForcePullRefusal, PullError, PullScope, SyncSession,
};
use atuin_client::settings::Settings;
use atuin_client::stores::Stores;
use atuin_common::encryption::paseto_v4;
use atuin_common::userio;
use atuin_domain::record::RecordTag;
use clap::Args;
use eyre::{Context as _, Result, eyre};

use crate::command::client::sync::sync_and_notify;
use crate::i18n::fl;

#[derive(Args, Debug)]
pub struct Pull {
    #[arg(long, short, help = fl!("arg-store-tag"))]
    pub tag: Option<RecordTag>,

    #[arg(
        long,
        default_value = "false",
        help = fl!("arg-store-pull-force"),
        long_help = fl!("arg-store-pull-force", "long")
    )]
    pub force: bool,

    #[arg(
        long,
        default_value = "100",
        help = fl!("arg-store-pull-page"),
        long_help = fl!("arg-store-pull-page", "long")
    )]
    pub page: NonZeroU64,
}

impl Pull {
    pub async fn run(&self, settings: &Arc<Settings>, stores: &Stores) -> Result<()> {
        let outcome = sync_and_notify(settings, async |outcome| {
            let key = paseto_v4::Key::try_load_from_path(&settings.key_path)
                .context("could not load encryption key")?;
            let session = SyncSession::builder()
                .store(stores.record_store().clone())
                .client_source(ClientSource::FromSettings {
                    settings,
                    caps: None,
                })
                .build()
                .connect()
                .await?
                .with_page_size(self.page);

            let scope = if self.force {
                PullScope::ReplaceLocal {
                    host_id: stores.host_id(),
                }
            } else {
                PullScope::Missing {
                    tag: self.tag.clone(),
                }
            };
            session.keyed(&key).pull(scope, outcome).await.map_err(|err| pull_error(err, settings))
        })
        .await?;
        userio::log::info!("store-pull-downloaded", count = outcome.downloaded.len());
        Ok(())
    }
}

/// The message that `store pull` shows for `err`.
fn pull_error(err: PullError, settings: &Settings) -> eyre::Report {
    match err {
        PullError::Refused(ForcePullRefusal::LocalAhead { series }) => {
            eyre!(fl!("store-pull-force-local-ahead", series = series))
        }
        PullError::Refused(ForcePullRefusal::NeverUploaded) => {
            eyre!(fl!("store-pull-force-never-uploaded", mode = settings.sync.mode.as_str()))
        }
        PullError::Sync(err) => err.into(),
    }
}
