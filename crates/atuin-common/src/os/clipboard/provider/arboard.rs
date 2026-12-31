use std::error::Error;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;

use super::Provider;

/// Clipboard implementation which calls [`arboard`].
pub struct Arboard(Arc<Mutex<arboard::Clipboard>>);

impl Arboard {
    pub fn new() -> Result<Self, arboard::Error> {
        Ok(Self(Arc::new(Mutex::new(arboard::Clipboard::new()?))))
    }
}

#[async_trait]
impl Provider for Arboard {
    fn name(&self) -> &'static str {
        "arboard"
    }

    async fn copy(&mut self, text: &str) -> Result<(), Box<dyn Error + Send + Sync>> {
        let clipboard = Arc::clone(&self.0);
        let text = text.to_owned();
        Ok(tokio::task::spawn_blocking(move || clipboard.lock().set_text(text)).await??)
    }
}
