use std::io::{self, BufRead as _, Write as _};
use std::{process, thread};

use arboard::SetExtLinux as _;
use wl_clipboard_rs::utils::is_primary_selection_supported;
use x11rb::connection::Connection as _;

use super::Answer;
use crate::env;
use crate::rmp::frame::{FrameError, encode_frame};

pub struct Server {
    clipboard: arboard::Clipboard,
    text: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error(transparent)]
    Stdio(#[from] io::Error),
    #[error(transparent)]
    Decode(#[from] rmp_serde::decode::Error),
    #[error(transparent)]
    Encode(#[from] FrameError),
}

impl Answer {
    pub fn send(&self) -> Result<(), ServerError> {
        let mut answer = Vec::new();
        encode_frame(self, &mut answer)?;

        let mut stdout = io::stdout();
        stdout.write_all(&answer)?;
        stdout.flush()?;

        Ok(())
    }
}

impl Server {
    pub fn new() -> Result<Self, arboard::Error> {
        Ok(Self {
            clipboard: arboard::Clipboard::new()?,
            text: None,
        })
    }

    pub fn run(mut self) -> ! {
        let _ = rustix::process::setsid();

        if let Err(err) = self.serve_client() {
            tracing::info!(?err, "lost the clipboard client");
        }

        let Some(copied) = self.text.take() else {
            process::exit(0);
        };

        self.wait_until_replaced(copied)
    }

    fn serve_client(&mut self) -> Result<(), ServerError> {
        let mut stdin = io::stdin().lock();

        while !stdin.fill_buf()?.is_empty() {
            let answer = match self.copy(rmp_serde::from_read(&mut stdin)?) {
                Ok(()) => Answer::Copied,
                Err(err) => Answer::Failed(err),
            };

            answer.send()?;
        }

        drop(stdin);
        Ok(())
    }

    fn copy(&mut self, text: String) -> Result<(), arboard::Error> {
        self.clipboard.set_text(&text)?;
        self.text = Some(text);

        Ok(())
    }

    fn wait_until_replaced(mut self, copied: String) -> ! {
        if self.is_replaced(&copied) {
            process::exit(0);
        }

        // On Wayland, the wait fails once the compositor exits.
        if !Self::uses_wayland() {
            thread::spawn(Self::wait_for_x_server);
        }

        let served = self.clipboard.set().wait().text(copied);
        process::exit(i32::from(served.is_err()))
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

    // `arboard` chooses between Wayland and X11 in the same way.
    fn uses_wayland() -> bool {
        env::var_os("WAYLAND_DISPLAY").is_some() && is_primary_selection_supported().is_ok()
    }

    fn wait_for_x_server() {
        let Ok((x_server, _)) = x11rb::connect(None) else {
            return;
        };

        while x_server.wait_for_event().is_ok() {}

        process::exit(1);
    }
}
