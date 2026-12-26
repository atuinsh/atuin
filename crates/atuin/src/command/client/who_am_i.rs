use std::sync::Arc;

use atuin_client::api_client;
use atuin_client::settings::Settings;
use eyre::{Result, bail};

use crate::i18n::fl;

pub async fn run(settings: &Arc<Settings>) -> Result<()> {
    if !settings.logged_in().await? {
        bail!(fl!("who-am-i-not-logged-in"));
    }
    let client = api_client::Client::from_settings(settings).await?;

    let me = client.me().await?;
    println!("{}", fl!("who-am-i-server", address = settings.sync_address.to_string()));
    println!("{}", fl!("who-am-i-username", username = me.username));
    Ok(())
}
