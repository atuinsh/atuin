use atuin_client::record::sqlite_store::SqliteStore;
use atuin_common::userio;
use clap::Args;
use eyre::Result;

#[derive(Args, Debug)]
pub struct Verify {}

impl Verify {
    pub async fn run(&self, store: &SqliteStore) -> Result<()> {
        userio::log::info!("store-verify-start");

        match store.verify().await {
            Ok(()) => userio::log::info!("store-verify-done"),
            Err(e) => userio::log::error!("store-verify-failed", error = format!("{e:#}")),
        }

        Ok(())
    }
}
