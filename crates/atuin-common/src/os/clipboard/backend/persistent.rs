use std::error::Error;

use super::Backend;
use crate::os::clipboard::persistent::Client;

pub struct Persistent;

impl Backend for Persistent {
    fn name(&self) -> &'static str {
        "persistent"
    }

    fn copy(&mut self, text: &str) -> Result<(), Box<dyn Error + Send + Sync>> {
        Ok(Client::get_or_start()?.copy(text)?)
    }
}
