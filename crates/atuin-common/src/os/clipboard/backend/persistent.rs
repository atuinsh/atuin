use std::error::Error;
use std::io;
use std::process::Command;

use super::Backend;
use crate::os::clipboard::persistent::{Client, ClientError};
use crate::os::unix::process::CommandExt as _;

pub struct Persistent {
    cli_args: &'static [&'static str],
    client: Option<Client>,
}

impl Persistent {
    pub fn new(cli_args: &'static [&'static str]) -> Self {
        Self {
            cli_args,
            client: None,
        }
    }

    fn get_or_start(&mut self) -> Result<&mut Client, ClientError> {
        let client = match self.client.take_if(Client::is_running) {
            Some(client) => client,
            None => Client::start(self.command().map_err(ClientError::Start)?)?,
        };

        Ok(self.client.insert(client))
    }

    fn command(&self) -> io::Result<Command> {
        let mut command = Command::current_exe()?;
        command.args(self.cli_args);
        Ok(command)
    }
}

impl Backend for Persistent {
    fn name(&self) -> &'static str {
        "persistent"
    }

    fn copy(&mut self, text: &str) -> Result<(), Box<dyn Error + Send + Sync>> {
        Ok(self.get_or_start()?.copy(text)?)
    }
}
