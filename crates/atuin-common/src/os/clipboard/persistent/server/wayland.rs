use async_trait::async_trait;
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, spawn_blocking};
use wl_clipboard_rs::copy::{MimeType, Options, Source};
use wl_clipboard_rs::utils::is_primary_selection_supported;

use super::SystemClipboard;
use crate::env;

/// Copies without `arboard`, which doesn't tell when another app replaces the text.
#[derive(Default)]
pub struct Wayland {
    serving: Option<JoinHandle<()>>,
}

impl Wayland {
    // `arboard` chooses between Wayland and X11 in the same way.
    pub fn is_available() -> bool {
        env::var_os("WAYLAND_DISPLAY").is_some() && is_primary_selection_supported().is_ok()
    }
}

#[async_trait]
impl SystemClipboard for Wayland {
    async fn copy(&mut self, text: String) -> Result<(), arboard::Error> {
        let (sender, prepared) = oneshot::channel();

        // The prepared copy has to stay on the thread that serves it.
        let serving = spawn_blocking(move || {
            let mut options = Options::new();
            options.foreground(true);

            match options.prepare_copy(Source::Bytes(text.into_bytes().into()), MimeType::Text) {
                Ok(copy) => {
                    let _ = sender.send(Ok(()));
                    let _ = copy.serve();
                }
                Err(err) => {
                    let _ = sender.send(Err(err));
                }
            }
        });

        prepared.await.expect("the thread sends a result").map_err(|err| {
            arboard::Error::Unknown {
                description: err.to_string(),
            }
        })?;
        self.serving = Some(serving);

        Ok(())
    }

    async fn wait_until_replaced(self: Box<Self>) {
        if let Some(serving) = self.serving {
            let _ = serving.await;
        }
    }
}
