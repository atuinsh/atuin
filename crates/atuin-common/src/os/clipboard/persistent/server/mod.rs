mod wayland;
mod x11;

use std::process;

use async_trait::async_trait;

use self::wayland::Wayland;
use self::x11::X11;
use super::Answer;
use crate::rmp::frame::{FrameError, read_frame, write_frame};

pub struct Server {
    clipboard: Box<dyn SystemClipboard>,
}

/// Serves the copied text to the apps that paste it.
#[async_trait]
trait SystemClipboard: Send {
    async fn copy(&mut self, text: String) -> Result<(), arboard::Error>;

    /// Returns at once if nothing was copied.
    async fn wait_until_replaced(self: Box<Self>);
}

impl Answer {
    pub async fn send(&self) -> Result<(), FrameError> {
        write_frame(&mut tokio::io::stdout(), self).await
    }
}

impl Server {
    pub fn new() -> Result<Self, arboard::Error> {
        let clipboard: Box<dyn SystemClipboard> = if Wayland::is_available() {
            Box::new(Wayland::default())
        } else {
            Box::new(X11::new()?)
        };

        Ok(Self { clipboard })
    }

    pub async fn run(mut self) -> ! {
        let _ = rustix::process::setsid();

        if let Err(err) = self.serve_client().await {
            tracing::info!(?err, "lost the clipboard client");
        }

        self.clipboard.wait_until_replaced().await;
        process::exit(0)
    }

    async fn serve_client(&mut self) -> Result<(), FrameError> {
        let mut stdin = tokio::io::stdin();

        while let Some(text) = read_frame(&mut stdin).await? {
            let answer = match self.clipboard.copy(text).await {
                Ok(()) => Answer::Copied,
                Err(err) => Answer::Failed(err),
            };

            answer.send().await?;
        }

        Ok(())
    }
}
