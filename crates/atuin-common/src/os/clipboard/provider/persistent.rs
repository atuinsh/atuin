use std::error::Error;
use std::io;
use std::process::Command;

use async_trait::async_trait;

use super::Provider;
use crate::os::clipboard::persistent::{Client, ClientError};
use crate::os::unix::process::CommandExt as _;

#[derive(Default)]
pub struct Persistent {
    client: Option<Client>,
}

impl Persistent {
    fn get_or_start(&mut self) -> Result<&mut Client, ClientError> {
        let client = match self.client.take_if(Client::is_running) {
            Some(client) => client,
            None => Client::start(Self::command().map_err(ClientError::Start)?)?,
        };

        Ok(self.client.insert(client))
    }

    fn command() -> io::Result<Command> {
        let mut command = Command::current_exe()?;
        command.args(["__internal", "persist-clipboard"]);
        Ok(command)
    }
}

#[async_trait]
impl Provider for Persistent {
    fn name(&self) -> &'static str {
        "persistent"
    }

    async fn copy(&mut self, text: &str) -> Result<(), Box<dyn Error + Send + Sync>> {
        Ok(self.get_or_start()?.copy(text).await?)
    }
}
