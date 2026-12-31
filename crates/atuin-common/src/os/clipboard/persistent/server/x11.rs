use arboard::SetExtLinux as _;
use async_trait::async_trait;
use tokio::task::spawn_blocking;
use x11rb::connection::Connection as _;

use super::SystemClipboard;

pub struct X11 {
    clipboard: arboard::Clipboard,
    text: Option<String>,
}

impl X11 {
    pub fn new() -> Result<Self, arboard::Error> {
        Ok(Self {
            clipboard: arboard::Clipboard::new()?,
            text: None,
        })
    }

    fn is_replaced(&mut self, copied: &str) -> bool {
        match self.clipboard.get_text() {
            Ok(text) if text != copied => return true,
            Err(arboard::Error::ContentNotAvailable) => return true,
            Ok(_) | Err(_) => {}
        }

        // The server copies only plain text, so another app has copied the same text.
        let has_html =
            matches!(self.clipboard.get().html(), Ok(_) | Err(arboard::Error::ConversionFailure));
        has_html || self.clipboard.get().file_list().is_ok()
    }

    /// Returns whether it could wait.
    fn wait_for_x_server_exit() -> bool {
        let Ok((x_server, _)) = x11rb::connect(None) else {
            return false;
        };

        while x_server.wait_for_event().is_ok() {}

        true
    }
}

#[async_trait]
impl SystemClipboard for X11 {
    async fn copy(&mut self, text: String) -> Result<(), arboard::Error> {
        self.clipboard.set_text(&text)?;
        self.text = Some(text);

        Ok(())
    }

    async fn wait_until_replaced(mut self: Box<Self>) {
        let Some(text) = self.text.take() else {
            return;
        };

        let replaced = spawn_blocking(move || {
            if !self.is_replaced(&text) {
                let _ = self.clipboard.set().wait().text(text);
            }
        });

        tokio::select! {
            _ = replaced => {}
            Ok(true) = spawn_blocking(Self::wait_for_x_server_exit) => {}
        }
    }
}
