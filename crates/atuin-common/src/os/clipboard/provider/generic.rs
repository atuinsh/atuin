use std::error::Error;

use async_trait::async_trait;

use super::Provider;

pub struct Generic<F>(pub F);

#[async_trait]
impl<F> Provider for Generic<F>
where
    F: FnMut(&str) -> Result<(), Box<dyn Error + Send + Sync>> + Send,
{
    fn name(&self) -> &'static str {
        "generic"
    }

    async fn copy(&mut self, text: &str) -> Result<(), Box<dyn Error + Send + Sync>> {
        (self.0)(text)
    }
}
