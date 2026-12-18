use atuin_client::record::sqlite_store::SqliteStore;
use atuin_client::settings::Settings;
use atuin_common::encryption::paseto_v4;
use atuin_common::userio;
use clap::Args;
use eyre::Result;
use secrecy::{ExposeSecret, SecretString};

use crate::command::client::key::replace_key;
use crate::i18n::fl;

#[derive(Args, Debug)]
pub struct Rekey {
    #[arg(help = fl!("arg-store-rekey-key"))]
    key: Option<SecretString>,
}

impl Rekey {
    pub async fn run(&self, settings: &Settings, store: &SqliteStore) -> Result<()> {
        let key: paseto_v4::Key = if let Some(key_str) = &self.key {
            userio::log::info!("store-rekey-specified-key");

            paseto_v4::Key::try_from_mnemonic(key_str.expose_secret())?
        } else {
            userio::log::info!("store-rekey-generated-key");
            paseto_v4::Key::generate()
        };

        userio::log::info!("store-rekey-saving-key");
        replace_key(settings, store, &key).await?;
        userio::log::info!("store-rekey-next-steps");

        Ok(())
    }
}
