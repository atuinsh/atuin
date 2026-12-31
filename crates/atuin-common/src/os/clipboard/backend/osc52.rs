use std::error::Error;
use std::io::{self, Write};

use super::Backend;
use crate::terminal::Writer;

/// Clipboard implementation via OSC52.
///
/// The OSC52 code asks the terminal to put the text in the system's clipboard.
pub struct Osc52;

#[derive(Debug, thiserror::Error)]
#[error("couldn't write to the terminal")]
struct Osc52Error(#[from] io::Error);

impl Backend for Osc52 {
    fn name(&self) -> &'static str {
        "OSC 52"
    }

    fn copy(&mut self, text: &str) -> Result<(), Box<dyn Error + Send + Sync>> {
        let base64 = base64::display::Base64Display::new(
            text.as_bytes(),
            &base64::engine::general_purpose::STANDARD,
        );

        Writer::new()
            .and_then(|mut terminal| {
                write!(terminal, "\x1b]52;c;{base64}\x07")?;
                terminal.flush()
            })
            .map_err(Osc52Error)?;

        Ok(())
    }
}
