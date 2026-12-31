use std::io::{self, BufRead as _, Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::{process, thread};

use arboard::SetExtLinux as _;
use x11rb::connection::Connection as _;

use super::Answer;
use crate::env;
use crate::path::PathBufExt as _;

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
    Encode(#[from] rmp_serde::encode::Error),
}

impl Answer {
    pub fn send(&self) -> Result<(), ServerError> {
        let mut stdout = io::stdout();
        rmp_serde::encode::write(&mut stdout, self)?;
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
        // In a session of its own, the server outlives the terminal that it was started from.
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
        match self.clipboard.get_text() {
            Ok(text) if text != copied => process::exit(0),
            Err(arboard::Error::ContentNotAvailable) => process::exit(0),
            Ok(_) | Err(_) => {}
        }

        thread::spawn(Self::wait_for_window_server);
        let served = self.clipboard.set().wait().text(copied);
        process::exit(i32::from(served.is_err()))
    }

    fn wait_for_window_server() {
        if let Some(mut compositor) = Self::connect_to_wayland() {
            let _ = compositor.read(&mut [0]);
            process::exit(1);
        }

        let Ok((x_server, _)) = x11rb::connect(None) else {
            return;
        };

        while x_server.wait_for_event().is_ok() {}

        process::exit(1);
    }

    fn connect_to_wayland() -> Option<UnixStream> {
        let display = env::var_nonempty("WAYLAND_DISPLAY")?;
        let runtime_dir = PathBuf::from(env::var_nonempty("XDG_RUNTIME_DIR").unwrap_or_default());
        UnixStream::connect(runtime_dir.joined(display)).ok()
    }
}
