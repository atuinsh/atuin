use std::error::Error;

use super::Backend;

pub struct Generic<F>(pub F);

impl<F> Backend for Generic<F>
where
    F: FnMut(&str) -> Result<(), Box<dyn Error + Send + Sync>> + Send,
{
    fn name(&self) -> &'static str {
        "generic"
    }

    fn copy(&mut self, text: &str) -> Result<(), Box<dyn Error + Send + Sync>> {
        (self.0)(text)
    }
}
