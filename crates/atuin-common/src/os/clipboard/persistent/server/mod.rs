mod wayland;
mod x11;

use std::{io, process};

use async_trait::async_trait;
use tokio::runtime::{self, Runtime};

use self::wayland::Wayland;
use self::x11::X11;
use super::Answer;
use crate::rmp::frame::{FrameError, read_frame, write_frame};

pub struct Server {
    runtime: Runtime,
}

/// Serves the copied text to the apps that paste it.
#[async_trait]
trait SystemClipboard: Send {
    async fn copy(&mut self, text: String) -> Result<(), arboard::Error>;

    /// Returns at once if nothing was copied.
    async fn wait_until_replaced(self: Box<Self>);
}

impl Answer {
    async fn send(&self) -> Result<(), FrameError> {
        write_frame(&mut tokio::io::stdout(), self).await
    }
}

impl Server {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            runtime: runtime::Builder::new_current_thread().build()?,
        })
    }

    pub fn run(self) -> ! {
        let _ = rustix::process::setsid();

        if let Err(err) = self.runtime.block_on(Self::serve()) {
            tracing::info!(?err, "couldn't answer the clipboard client");
        }

        process::exit(0)
    }

    async fn serve() -> Result<(), FrameError> {
        let mut clipboard = match Self::open_clipboard() {
            Ok(clipboard) => clipboard,
            // The client reads this as the answer to its first text.
            Err(err) => return Answer::Failed(err).send().await,
        };

        if let Err(err) = Self::serve_client(&mut *clipboard).await {
            tracing::info!(?err, "lost the clipboard client");
        }

        clipboard.wait_until_replaced().await;
        Ok(())
    }

    fn open_clipboard() -> Result<Box<dyn SystemClipboard>, arboard::Error> {
        if Wayland::is_available() {
            return Ok(Box::new(Wayland::default()));
        }

        Ok(Box::new(X11::new()?))
    }

    async fn serve_client(clipboard: &mut dyn SystemClipboard) -> Result<(), FrameError> {
        let mut stdin = tokio::io::stdin();

        while let Some(text) = read_frame(&mut stdin).await? {
            let answer = match clipboard.copy(text).await {
                Ok(()) => Answer::Copied,
                Err(err) => Answer::Failed(err),
            };

            answer.send().await?;
        }

        Ok(())
    }
}
