/// Clipboard implementation which calls [`arboard`].
pub struct Arboard(arboard::Clipboard);

impl Arboard {
    pub fn new() -> Result<Self, arboard::Error> {
        arboard::Clipboard::new().map(Self)
    }
}

impl super::Backend for Arboard {
    fn name(&self) -> &'static str {
        "arboard"
    }

    fn copy(&mut self, text: &str) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        Ok(self.0.set_text(text)?)
    }
}
