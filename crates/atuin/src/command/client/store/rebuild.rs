use atuin_client::settings::Settings;
use atuin_client::stores::Stores;
use clap::Args;
use eyre::{Result, bail};

#[cfg(feature = "daemon")]
use crate::command::client::daemon;

#[derive(Args, Debug)]
pub struct Rebuild {
    pub tag: String,
}

impl Rebuild {
    pub async fn run(&self, settings: &Settings, stores: &Stores) -> Result<()> {
        // keep it as a string and not an enum atm
        // would be super cool to build this dynamically in the future
        // eg register handles for rebuilding various tags without having to make this part of the
        // binary big
        match self.tag.as_str() {
            "history" => {
                self.rebuild_history(settings, stores).await?;
            }

            // Scripts are read from their decoded records, which the legacy migration wrote when
            // this command opened the store. The view refuses if legacy scripts are still pending.
            "scripts" => {
                let _ = stores.scripts().await?;
            }

            // `ai-session` is the record tag for threads.
            #[cfg(feature = "ai")]
            "threads" | "ai-session" => {
                super::reset_ai_sessions(settings, stores).await?;
            }

            tag => {
                bail!("unknown tag: {tag}");
            }
        }

        Ok(())
    }

    /// The daemon owns the rebuild when enabled; otherwise we rebuild locally.
    #[cfg_attr(not(feature = "daemon"), allow(unused_variables))]
    async fn rebuild_history(&self, settings: &Settings, stores: &Stores) -> Result<()> {
        #[cfg(feature = "daemon")]
        if settings.daemon.enabled {
            daemon::rebuild_history(settings).await?;
            return Ok(());
        }

        stores.history().rebuild().await?;

        Ok(())
    }
}
