use std::io::{self, BufRead as _, BufReader};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use super::Answer;

/// A client which allows you to talk to a [persistent server](super::Server).
#[derive(Debug)]
pub struct Client {
    server: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("couldn't start the clipboard server")]
    Start(#[source] io::Error),
    #[error("couldn't read the clipboard server's answer")]
    Read(#[from] io::Error),
    #[error("couldn't decode the clipboard server's answer")]
    Decode(#[from] rmp_serde::decode::Error),
    #[error("the clipboard server exited before copying")]
    Exited,
    #[error(transparent)]
    Clipboard(#[from] arboard::Error),
}

impl Client {
    pub fn start(mut command: Command) -> Result<Self, ClientError> {
        let mut server = command
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(ClientError::Start)?;

        let stdin = server.stdin.take().expect("stdin is piped");
        let stdout = BufReader::new(server.stdout.take().expect("stdout is piped"));

        Ok(Self {
            server,
            stdin,
            stdout,
        })
    }

    pub fn copy(&mut self, text: &str) -> Result<(), ClientError> {
        let _ = rmp_serde::encode::write(&mut self.stdin, text);

        if self.stdout.fill_buf()?.is_empty() {
            return Err(ClientError::Exited);
        }

        match rmp_serde::from_read(&mut self.stdout)? {
            Answer::Copied => Ok(()),
            Answer::Failed(err) => Err(err.into()),
        }
    }

    pub fn is_running(&mut self) -> bool {
        matches!(self.server.try_wait(), Ok(None))
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn sh(script: &str) -> Client {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        Client::start(command).unwrap()
    }

    /// A shell command that prints `answer` as the server would.
    fn print(answer: &Answer) -> String {
        let escaped: String =
            rmp_serde::to_vec(answer).unwrap().iter().map(|byte| format!("\\{byte:03o}")).collect();
        format!("printf '{escaped}'")
    }

    #[rstest]
    #[case::plain("text")]
    #[case::multi_line("first\nsecond\n")]
    #[case::non_ascii("ünïcödé ✓")]
    fn the_server_receives_the_text_intact(#[case] text: &str) {
        let dir = tempfile::tempdir().unwrap();
        let received = dir.path().join("received");
        let length = rmp_serde::to_vec(text).unwrap().len();
        let mut client =
            sh(&format!("head -c {length} >'{}'; {}", received.display(), print(&Answer::Copied)));

        client.copy(text).unwrap();

        let received = std::fs::read(received).unwrap();
        assert_eq!(rmp_serde::from_slice::<String>(&received).unwrap(), text);
    }

    #[rstest]
    fn one_server_takes_several_texts() {
        let copied = print(&Answer::Copied);
        let mut client = sh(&format!("{copied}; {copied}; cat >/dev/null"));
        client.copy("first").unwrap();
        client.copy("second").unwrap();
        assert!(client.is_running());
    }

    #[rstest]
    #[case::without_a_description(arboard::Error::ClipboardOccupied)]
    #[case::with_a_description(arboard::Error::Unknown { description: "first\nsecond".to_owned() })]
    fn the_servers_error_arrives_intact(#[case] error: arboard::Error) {
        let expected = format!("{error:?}");
        let err = sh(&print(&Answer::Failed(error))).copy("text").unwrap_err();
        assert!(
            matches!(&err, ClientError::Clipboard(err) if format!("{err:?}") == expected),
            "{err:?}"
        );
    }

    #[rstest]
    fn an_unexpected_answer_is_an_error() {
        let err = sh("printf 'no display'").copy("text").unwrap_err();
        assert!(matches!(err, ClientError::Decode(_)), "{err:?}");
    }

    #[rstest]
    #[case::exits_silently("head -c 1 >/dev/null; exit 3")]
    #[case::ignores_stdin("exit 0")]
    fn a_server_that_dies_without_answering_is_an_error(#[case] script: &str) {
        let err = sh(script).copy("text").unwrap_err();
        assert!(matches!(err, ClientError::Exited), "{err:?}");
    }

    #[rstest]
    fn a_server_that_cant_start_is_an_error() {
        let err = Client::start(Command::new("/nonexistent/atuin")).unwrap_err();
        assert!(matches!(err, ClientError::Start(_)), "{err:?}");
    }

    #[rstest]
    fn the_server_runs_in_the_root_directory() {
        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path().join("directory");
        let copied = print(&Answer::Copied);
        sh(&format!("pwd >'{}'; {copied}", directory.display())).copy("text").unwrap();
        assert_eq!(std::fs::read_to_string(directory).unwrap(), "/\n");
    }
}
