use atuin_client::record::sqlite_store::SqliteStore;
use atuin_common::userio;
use clap::Args;
use eyre::Result;

#[derive(Args, Debug)]
pub struct Purge {}

impl Purge {
    pub async fn run(&self, store: &SqliteStore) -> Result<()> {
        userio::log::info!("store-purge-start");

        if let Err(e) = store.purge().await {
            userio::log::error!("store-purge-failed", error = format!("{e:#}"));
            return Ok(());
        }

        userio::log::info!("store-purge-done");
        Ok(())
    }
}
