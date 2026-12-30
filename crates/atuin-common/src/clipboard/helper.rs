//! The clipboard helper, a detached process that owns the clipboard so the parent can exit without
//! losing the copied text.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::process::{Child, Command, Stdio};

use parking_lot::Mutex;

use super::CopyError;

/// The arguments that start the helper, which runs [`serve_from_stdio`].
///
/// See `Cmd::PersistClipboard` in crates/atuin/src/command/client/internal.rs.
const ARGS: [&str; 2] = ["__internal", "persist-clipboard"];

/// The first line of the helper's answer on stdout.
#[derive(Debug, PartialEq, Eq, strum_macros::Display, strum_macros::EnumString)]
#[strum(serialize_all = "lowercase")]
enum Answer {
    /// The text is on the clipboard.
    Ok,
    /// The helper couldn't put the text on the clipboard. The error message follows on the next
    /// lines, and the helper exits after it.
    Err,
}

/// How often the helper checks that the display server is still running.
const LIVENESS_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

/// A clipboard helper that is ready to start.
pub struct Helper {
    command: Command,
}

impl Helper {
    pub fn new() -> Result<Self, CopyError> {
        use std::os::unix::process::CommandExt as _;

        /// The executable that this process is running. It runs even after an upgrade has replaced
        /// or deleted the file that this process was started from.
        const SELF_EXE: &str = "/proc/self/exe";

        let exe = crate::os::process::current_exe().map_err(CopyError::Spawn)?;
        // The helper has to be the same build as this process, because the two have to agree on
        // the helper's answers. Without `/proc`, the helper runs from `exe`.
        let mut command = if std::fs::exists(SELF_EXE).unwrap_or(false) {
            let mut command = Command::new(SELF_EXE);
            // The process tree shows the helper as `atuin`.
            command.arg0(exe);
            command
        } else {
            Command::new(exe)
        };
        // The helper can run for hours. In the root directory, it doesn't keep the caller's file
        // system busy, so that file system can still be unmounted.
        command.args(ARGS).current_dir("/");
        Ok(Self { command })
    }

    /// Start the helper with `text`, and return once the helper has put the text on the clipboard.
    /// The helper keeps serving the text after this process exits.
    pub fn copy(mut self, text: &str) -> Result<(), CopyError> {
        /// The helpers that this process has started. Each copy reaps the helpers that have exited,
        /// so they don't stay as zombies under a process that copies many times.
        static STARTED: Mutex<Vec<Child>> = Mutex::new(Vec::new());

        let mut started = STARTED.lock();
        started.retain_mut(|helper| matches!(helper.try_wait(), Ok(None)));
        let mut child = self
            .command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(CopyError::Spawn)?;
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");
        started.push(child);
        drop(started);

        // Writing fails if the helper exits without reading all of the text. The helper's answer,
        // or the lack of one, then says what went wrong.
        let _ = stdin.write_all(text.as_bytes());
        drop(stdin);

        let mut stdout = BufReader::new(stdout);
        let mut answer = String::new();
        stdout.read_line(&mut answer)?;
        if answer.is_empty() {
            return Err(CopyError::HelperExited);
        }
        answer.truncate(answer.trim_end_matches('\n').len());
        match answer.parse() {
            Ok(Answer::Ok) => return Ok(()),
            Ok(Answer::Err) => {}
            Err(_) => return Err(CopyError::UnexpectedAnswer(answer)),
        }
        answer.clear();
        stdout.read_to_string(&mut answer)?;
        answer.truncate(answer.trim_end_matches('\n').len());
        Err(CopyError::Helper(answer))
    }
}

/// Put the text from stdin on the clipboard, and keep it there until another app takes the
/// clipboard.
///
/// This is the clipboard helper that [`copy`](super::copy) starts on Linux. It answers on stdout
/// with the line `ok` once the text is on the clipboard. Otherwise, it answers with the line `err`
/// and an error message, and exits.
///
/// # Errors
///
/// If the text couldn't be read from stdin or put on the clipboard.
pub fn serve_from_stdio() -> Result<(), CopyError> {
    use arboard::SetExtLinux as _;

    // In a session of its own, the helper outlives the terminal that it was started from.
    let _ = rustix::process::setsid();

    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text)?;

    let mut stdout = std::io::stdout().lock();
    let copied = arboard::Clipboard::new().and_then(|mut clipboard| {
        // Set the clipboard once up front so we can tell the parent whether it was successful
        // (by replying "ok" or "err"). We also set the clipboard below with `.wait().text()`, but
        // in the success case, that won't return for a long time, so we wouldn't be able to respond
        // to the parent promptly.
        clipboard.set_text(&text)?;
        exit_when_the_display_server_exits()?;
        Ok(clipboard)
    });

    let mut clipboard = match copied {
        Ok(clipboard) => clipboard,
        Err(e) => {
            writeln!(stdout, "{}\n{e}", Answer::Err)?;
            return Err(e.into());
        }
    };
    writeln!(stdout, "{}", Answer::Ok)?;
    stdout.flush()?;

    clipboard.set().wait().text(text)?;
    Ok(())
}

/// Exit this process once the clipboard can't be read several times in a row, which means that
/// the display server has exited.
///
/// arboard's X11 `wait` never returns after the X server exits, so without this check the helper
/// would keep running forever.
fn exit_when_the_display_server_exits() -> Result<(), arboard::Error> {
    /// How many checks in a row have to fail. A single failed read can be transient, and the
    /// helper's exit would lose the text.
    const FAILED_CHECKS: u32 = 3;

    let mut clipboard = arboard::Clipboard::new()?;
    std::thread::spawn(move || {
        let mut failed = 0;
        loop {
            std::thread::sleep(LIVENESS_INTERVAL);
            // On X11, reading a clipboard that the helper owns costs one round trip to the X
            // server. On Wayland, it costs one copy of the text through a pipe.
            if clipboard.get_text().is_ok() {
                failed = 0;
                continue;
            }
            failed += 1;
            if failed == FAILED_CHECKS {
                std::process::exit(1);
            }
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use rstest::rstest;

    use super::*;

    fn sh(script: &str) -> Helper {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        Helper { command }
    }

    #[rstest]
    fn an_answer_reads_back_as_itself(#[values(Answer::Ok, Answer::Err)] answer: Answer) {
        assert_eq!(answer.to_string().parse::<Answer>().unwrap(), answer);
    }

    #[rstest]
    fn a_helper_that_answers_ok_copies() {
        sh("cat >/dev/null; echo ok").copy("text").unwrap();
    }

    #[rstest]
    #[case::one_line("printf 'err\\nno display\\n'", "no display")]
    #[case::that_reads_ok("printf 'err\\nok\\n'", "ok")]
    #[case::multi_line("printf 'err\\nfirst\\nsecond\\n'", "first\nsecond")]
    fn a_helper_error_is_reported_with_its_message(#[case] answer: &str, #[case] expected: &str) {
        let script = format!("cat >/dev/null; {answer}; exit 1");
        let err = sh(&script).copy("text").unwrap_err();
        assert!(matches!(&err, CopyError::Helper(message) if message == expected), "{err:?}");
    }

    #[rstest]
    fn an_unexpected_answer_is_an_error() {
        let err = sh("cat >/dev/null; echo 'no display'; exit 1").copy("text").unwrap_err();
        assert!(
            matches!(&err, CopyError::UnexpectedAnswer(answer) if answer == "no display"),
            "{err:?}"
        );
    }

    #[rstest]
    #[case::exits_silently("cat >/dev/null; exit 3")]
    #[case::ignores_stdin("exit 0")]
    fn a_helper_that_dies_without_answering_is_an_error(#[case] script: &str) {
        let err = sh(script).copy("text").unwrap_err();
        assert!(matches!(err, CopyError::HelperExited), "{err:?}");
    }

    #[rstest]
    fn a_helper_that_has_exited_is_reaped_by_the_next_copy() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let script = format!("cat >/dev/null; echo $$ >'{}'; echo ok", pid_file.display());
        sh(&script).copy("text").unwrap();
        let pid = std::fs::read_to_string(pid_file).unwrap();
        let stat = format!("/proc/{}/stat", pid.trim());
        // The fields after the parenthesized command name start with the state.
        let state = || {
            let stat = std::fs::read_to_string(&stat).ok()?;
            stat.rsplit_once(") ")?.1.chars().next()
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while state() != Some('Z') {
            assert!(std::time::Instant::now() < deadline, "the helper didn't exit");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        sh("cat >/dev/null; echo ok").copy("text").unwrap();

        assert_eq!(state(), None, "the helper is still a zombie");
    }

    #[rstest]
    fn the_helper_runs_in_the_root_directory() {
        let helper = Helper::new().unwrap();
        assert_eq!(helper.command.get_current_dir(), Some(std::path::Path::new("/")));
    }

    #[rstest]
    fn a_helper_that_cant_start_is_an_error() {
        let err = Helper {
            command: Command::new("/nonexistent/atuin"),
        }
        .copy("text")
        .unwrap_err();
        assert!(matches!(err, CopyError::Spawn(_)), "{err:?}");
    }

    #[rstest]
    #[case::plain("text")]
    #[case::multi_line("first\nsecond\n")]
    #[case::non_ascii("ünïcödé ✓")]
    fn the_helper_receives_the_text_intact(#[case] text: &str) {
        let dir = tempfile::tempdir().unwrap();
        let received = dir.path().join("received");
        let script = format!("cat >'{}'; echo ok", received.display());
        sh(&script).copy(text).unwrap();
        assert_eq!(std::fs::read_to_string(received).unwrap(), text);
    }
}
