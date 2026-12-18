use std::num::NonZeroU64;
use std::sync::Arc;

use atuin_client::record::sync::{ClientSource, PushError, PushScope, SyncSession};
use atuin_client::settings::Settings;
use atuin_client::stores::Stores;
use atuin_common::encryption::paseto_v4;
use atuin_common::userio;
use atuin_domain::record::{HostId, RecordTag};
use clap::Args;
use eyre::{Context as _, Result, eyre};
use uuid::Uuid;

use crate::i18n::fl;

#[derive(Args, Debug)]
pub struct Push {
    #[arg(long, short, help = fl!("arg-store-tag"))]
    pub tag: Option<RecordTag>,

    #[arg(long, help = fl!("arg-store-push-host"))]
    pub host: Option<Uuid>,

    #[arg(
        long,
        default_value = "false",
        help = fl!("arg-store-push-force"),
        long_help = fl!("arg-store-push-force", "long")
    )]
    pub force: bool,

    #[arg(
        long,
        default_value = "100",
        help = fl!("arg-store-push-page"),
        long_help = fl!("arg-store-push-page", "long")
    )]
    pub page: NonZeroU64,
}

impl Push {
    pub async fn run(&self, settings: &Arc<Settings>, stores: &Stores) -> Result<()> {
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
            PushScope::ReplaceRemote
        } else {
            PushScope::Series {
                host: self.host.map_or_else(|| stores.host_id(), HostId),
                tag: self.tag.clone(),
            }
        };
        let uploaded = session.keyed(&key).push(scope).await.map_err(push_error)?;

        userio::log::info!("store-push-uploaded", count = uploaded);

        Ok(())
    }
}

/// The message that `store push` shows for `err`.
fn push_error(err: PushError) -> eyre::Report {
    match err {
        PushError::SkippedRecords(skipped) => eyre!(fl!(
            "store-push-force-skipped",
            wrong_key = skipped.wrong_key,
            corrupt = skipped.corrupt,
            unknown_version = skipped.unknown_version
        )),
        PushError::Sync(err) => err.into(),
    }
}
