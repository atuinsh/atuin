use std::error::Error;

use async_trait::async_trait;
use tokio::task::spawn_blocking;
use x11rb::connection::Connection as _;
use x11rb::errors::ReplyError;
use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xproto::{Atom, ConnectionExt as _, Window};
use x11rb::rust_connection::RustConnection;

use super::SystemClipboard;

pub struct X11 {
    clipboard: arboard::Clipboard,
    /// Gets an event whenever the clipboard changes hands.
    x_server: RustConnection,
    selection: Atom,
    /// The window that `arboard` served the last copy from.
    window: Option<Window>,
}

impl X11 {
    pub fn new() -> Result<Self, arboard::Error> {
        let clipboard = arboard::Clipboard::new()?;
        let (x_server, selection) = Self::watch().map_err(|err| arboard::Error::Unknown {
            description: err.to_string(),
        })?;

        Ok(Self {
            clipboard,
            x_server,
            selection,
            window: None,
        })
    }

    fn watch() -> Result<(RustConnection, Atom), Box<dyn Error>> {
        let (x_server, screen) = x11rb::connect(None)?;
        let root = x_server.setup().roots[screen].root;
        let selection = x_server.intern_atom(false, b"CLIPBOARD")?.reply()?.atom;

        // The X server rejects other XFIXES requests before this one.
        x_server.xfixes_query_version(1, 0)?.reply()?;
        x_server
            .xfixes_select_selection_input(
                root,
                selection,
                SelectionEventMask::SET_SELECTION_OWNER,
            )?
            .check()?;

        Ok((x_server, selection))
    }

    fn owner(&self) -> Result<Window, ReplyError> {
        Ok(self.x_server.get_selection_owner(self.selection)?.reply()?.owner)
    }

    fn is_serving(&self) -> bool {
        self.window.is_some() && self.owner().ok() == self.window
    }

    fn wait_for_another_owner(&self) {
        // Waiting for an event fails once the X server exits.
        while self.is_serving() && self.x_server.wait_for_event().is_ok() {}
    }
}

#[async_trait]
impl SystemClipboard for X11 {
    async fn copy(&mut self, text: String) -> Result<(), arboard::Error> {
        self.clipboard.set_text(text)?;
        // `set_text` returns before the X server has handled the copy. Reading the clipboard over the
        // same connection waits for that, so `owner` can't return the previous window.
        let _ = self.clipboard.get_text();
        self.window = self.owner().ok();

        Ok(())
    }

    async fn wait_until_replaced(self: Box<Self>) {
        let _ = spawn_blocking(move || self.wait_for_another_owner()).await;
    }
}
