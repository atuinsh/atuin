//! The `apps` command: lists the applications that expose readable content.

use std::fmt::{self, Write as _};
use std::fs::File;
use std::io::{BufWriter, IsTerminal as _, Write as _};

use atuin_desktop_capture::link::process::AppsRecord;
use atuin_desktop_capture::{
    Access, AccessLifetime, Backend, Desktop, Inspect as _, Platform as _, Purpose, Remedy,
    UnreadyApp,
};
use eyre::WrapErr as _;
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, BufReader};

use crate::access::{Presence, connect_if_present};
use crate::doctor::{ReadableApp, ReportCaller};
use crate::session::{self, Woken};

/// Walks through the steps that list the applications whose content this desktop exposes.
///
/// The command ends by putting the applications whose content it could read where `output`
/// says. The hints show commands that start with `command`. For example, `atuin
/// desktop-capture apps`.
///
/// # Errors
///
/// Fails without the permission to use the accessibility API, when the accessibility
/// service fails in a way that the command cannot explain, and when the record can't be written.
pub async fn run(command: &str, output: Output) -> eyre::Result<()> {
    step(1, "Permission to use the accessibility API");
    check_access()?;

    step(2, "Accessibility service");
    let Some(mut backend) = find_service(command).await? else {
        return Ok(());
    };

    step(3, "Session environment");
    session::print_session_variables("   ");

    step(4, "Running applications");
    // The command stays connected from here on, which keeps the applications awake while the user
    // restarts one.
    let woken = ready_apps(&mut backend).await?;

    step(5, "Result");
    let readable = crate::doctor::report(&backend, woken, command, ReportCaller::Apps).await?;

    step(6, "Applications to capture");
    let suggested = suggestion(readable);
    for name in &suggested.prompt_only {
        if suggested.kept.is_empty() {
            println!("   Leaving out {name}, which shows only system prompts.");
        } else {
            println!("   The list below leaves out {name}, which shows only system prompts.");
        }
    }
    if suggested.kept.is_empty() {
        println!("   No application exposes readable content yet.");
        return Ok(());
    }
    match output {
        Output::Terminal => print_apps_setting(&suggested.kept),
        Output::Record(file) => write_record(file, suggested.kept)?,
    }
    Ok(())
}

/// Where `apps` puts the applications to capture.
#[derive(Debug)]
pub enum Output {
    /// Print the `apps` setting for the user to copy into the configuration.
    Terminal,
    /// Write an [`AppsRecord`] to this file, for Atuin to write into the configuration.
    Record(File),
}

/// Fails unless this process has the permission to use the accessibility API, and tells how
/// long the permission lasts.
fn check_access() -> eyre::Result<()> {
    if Desktop::access() == Access::Denied {
        let program = crate::program_name();
        eyre::bail!("{program} needs the Accessibility permission. Run `atuin setup` to grant it.");
    }
    println!("   Granted.");
    print_access_lifetime();
    // An alert that asked for the permission can stay open after the grant.
    Desktop::close_access_request();
    Ok(())
}

fn print_access_lifetime() {
    match Desktop::access_lifetime() {
        AccessLifetime::Durable => {}
        AccessLifetime::ThisBuild => {
            println!(
                "   The permission covers this exact build only. An update needs a new grant."
            );
            println!("   A signing certificate keeps the grant across updates. Run `atuin setup`");
            println!("   again to create one.");
        }
        AccessLifetime::Unknown => {
            println!("   Could not read the code signature. The permission may not last.");
        }
    }
}

/// Connects to the accessibility service. Returns `None` when no desktop session is running,
/// after the function prints the reason and how to fix it.
async fn find_service(command: &str) -> eyre::Result<Option<Desktop>> {
    match connect_if_present(Purpose::Inspect).await? {
        Presence::Present(backend) => {
            println!("   Found.");
            Ok(Some(backend))
        }
        Presence::Denied => {
            let program = crate::program_name();
            eyre::bail!(
                "{program} needs the Accessibility permission. Run `atuin setup` to grant it."
            );
        }
        Presence::Absent(reason) => {
            println!("   Not available: {reason}");
            if let Some(instructions) = Desktop::service_instructions() {
                println!("   {instructions} Then rerun `{command} apps`.");
            }
            Ok(None)
        }
    }
}

/// Wakes the running applications of `backend`, and walks the user through the applications
/// that stay unready.
async fn ready_apps(backend: &mut Desktop) -> eyre::Result<Woken> {
    let woken = session::wake_apps(
        backend,
        "   Asked the running applications to expose their content. Waiting…",
    )
    .await;
    let unready = backend.unready_apps().await?;
    if unready.is_empty() {
        println!("   Nothing to do.");
    }
    let mut stdin = (!unready.is_empty() && std::io::stdin().is_terminal())
        .then(|| BufReader::new(tokio::io::stdin()));
    for app in &unready {
        if remedy(backend, app, stdin.as_mut()).await == WaitOutcome::Eof {
            stdin = None;
        }
    }
    Ok(woken)
}

/// The applications that `apps` proposes to capture, separated from those that show only system
/// prompts.
#[derive(Debug, PartialEq, Eq)]
struct Suggestion {
    kept: Vec<String>,
    prompt_only: Vec<String>,
}

/// Partitions `readable` into applications to suggest and applications that show only system
/// prompts.
///
/// The text of a system prompt says nothing about the user's work. Atuin writes the suggestion
/// into the configuration, so a name in the suggestion keeps that application captured until
/// the user removes it. `apps = "all"` still captures the prompts.
fn suggestion(readable: Vec<ReadableApp>) -> Suggestion {
    let mut kept = Vec::with_capacity(readable.len());
    let mut prompt_only = Vec::new();
    for app in readable {
        if app.shows_only_prompts {
            prompt_only.push(app.name);
        } else {
            kept.push(app.name);
        }
    }
    Suggestion { kept, prompt_only }
}

/// Formats a slice of strings as a TOML array of basic strings without intermediate allocations.
struct TomlStringArray<'a>(&'a [String]);

impl fmt::Display for TomlStringArray<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_char('[')?;
        for (index, item) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str(", ")?;
            }
            f.write_char('"')?;
            for c in item.chars() {
                match c {
                    '"' => f.write_str("\\\"")?,
                    '\\' => f.write_str("\\\\")?,
                    '\u{0008}' => f.write_str("\\b")?,
                    '\t' => f.write_str("\\t")?,
                    '\n' => f.write_str("\\n")?,
                    '\u{000C}' => f.write_str("\\f")?,
                    '\r' => f.write_str("\\r")?,
                    '\u{0000}'..='\u{001F}' | '\u{007F}' => {
                        write!(f, "\\u{:04X}", u32::from(c))?;
                    }
                    _ => f.write_char(c)?,
                }
            }
            f.write_char('"')?;
        }
        f.write_char(']')
    }
}

/// Prints the configuration line that selects the applications named `suggested`.
fn print_apps_setting(suggested: &[String]) {
    println!("   To capture the applications that exposed readable content above, put this");
    println!("   line into the [desktop_capture] section of the Atuin configuration, or");
    println!("   write apps = \"all\" to capture every application:");
    println!("   apps = {}", TomlStringArray(suggested));
}

/// Writes `suggested` to `file` as one [`AppsRecord`].
fn write_record(file: File, suggested: Vec<String>) -> eyre::Result<()> {
    let mut writer = BufWriter::new(file);
    serde_json::to_writer(&mut writer, &AppsRecord { apps: suggested })
        .wrap_err("writing the applications to capture")?;
    writer.flush().wrap_err("flushing the applications to capture")
}

/// Outcome of waiting for the user to press Enter on standard input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitOutcome {
    /// The user pressed Enter, or waiting was not required.
    Continued,
    /// Standard input reached EOF or failed to read, so later prompts skip waiting.
    Eof,
}

async fn remedy<B, R>(backend: &mut B, app: &UnreadyApp, stdin: Option<&mut R>) -> WaitOutcome
where
    B: Backend,
    R: AsyncBufRead + Unpin,
{
    let UnreadyApp { name, pid, .. } = app;
    match app.remedy {
        Remedy::Restart => {
            println!(
                "   ACTION NEEDED: {name} (pid {pid}) started before a client was connected and \
                 keeps its content to itself. Restart it now."
            );
            wait_if_interactive(backend, stdin).await
        }
        Remedy::RestartWithVariable => {
            println!(
                "   ACTION NEEDED: {name} (pid {pid}) runs in a sandbox that hides whether a \
                 client is connected, and keeps its content to itself. Restart it once the \
                 session has the variable above."
            );
            wait_if_interactive(backend, stdin).await
        }
        // The library can name remedies that this version does not know.
        _ => {
            println!("   {name} (pid {pid}) does not expose its content.");
            WaitOutcome::Continued
        }
    }
}

/// Waits for Enter when `stdin` is available, draining `backend` concurrently.
async fn wait_if_interactive<B, R>(backend: &mut B, stdin: Option<&mut R>) -> WaitOutcome
where
    B: Backend,
    R: AsyncBufRead + Unpin,
{
    let Some(reader) = stdin else {
        return WaitOutcome::Continued;
    };
    print!("   Press Enter when that is done. ");
    let _ = std::io::stdout().flush();
    let outcome = wait_for_enter_from(backend, reader).await;
    if outcome == WaitOutcome::Eof {
        println!();
    }
    outcome
}

/// Reads a line from `reader` while draining `backend.next()` concurrently.
async fn wait_for_enter_from<B, R>(backend: &mut B, reader: &mut R) -> WaitOutcome
where
    B: Backend,
    R: AsyncBufRead + Unpin,
{
    let mut line = String::new();
    let mut read = std::pin::pin!(reader.read_line(&mut line));
    let result = loop {
        tokio::select! {
            result = &mut read => break result,
            event = backend.next() => {
                if event.is_none() {
                    break read.await;
                }
            }
        }
    };
    match result {
        Ok(0) | Err(_) => WaitOutcome::Eof,
        Ok(_) => WaitOutcome::Continued,
    }
}

fn step(number: u8, title: &str) {
    println!("\n{number}. {title}");
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Seek as _};
    use std::time::Duration;

    use atuin_desktop_capture::Event;
    use atuin_desktop_capture::testing::{Page, Script, at};
    use proptest::prelude::*;
    use rstest::rstest;
    use tokio::io::AsyncWriteExt as _;

    use super::*;

    #[rstest]
    #[case::prompt(true, &["firefox"], &["kate"])]
    #[case::application(false, &["kate", "firefox"], &[])]
    fn the_suggestion_leaves_out_system_prompts(
        #[case] shows_only_prompts: bool,
        #[case] kept: &[&str],
        #[case] prompt_only: &[&str],
    ) {
        let readable = vec![
            ReadableApp {
                name: "kate".to_owned(),
                shows_only_prompts,
            },
            ReadableApp {
                name: "firefox".to_owned(),
                shows_only_prompts: false,
            },
        ];
        assert_eq!(suggestion(readable), Suggestion {
            kept: names(kept),
            prompt_only: names(prompt_only),
        });
    }

    /// The record reaches Atuin through the file that Atuin passes.
    #[rstest]
    fn the_record_reaches_the_reader() {
        let writer = tempfile::tempfile().unwrap();
        let mut reader = writer.try_clone().unwrap();

        write_record(writer, names(&["kate", "firefox"])).unwrap();

        reader.rewind().unwrap();
        let mut json = String::new();
        reader.read_to_string(&mut json).unwrap();
        let record: AppsRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(record.apps, ["kate", "firefox"]);
    }

    #[derive(serde::Deserialize)]
    struct AppsConfig {
        apps: Vec<String>,
    }

    proptest! {
        #[rstest]
        fn toml_string_array_round_trips_through_toml(
            values in prop::collection::vec(".*", 0..8)
        ) {
            let doc = format!("apps = {}", TomlStringArray(&values));
            let parsed: AppsConfig = toml::from_str(&doc).unwrap();
            prop_assert_eq!(parsed.apps, values);
        }
    }

    #[rstest]
    #[tokio::test(start_paused = true)]
    async fn wait_for_enter_drains_backend_events_while_waiting() {
        let mut script = Script::new(
            [
                at(10, Event::Activated { window: "kate/1" }),
                at(20, Event::Deactivated { window: "kate/1" }),
            ],
            [Page::new("kate/1", "notes")],
        );
        let (mut writer, reader) = tokio::io::duplex(64);
        let mut reader = BufReader::new(reader);

        let press_enter = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            writer.write_all(b"\n").await.unwrap();
        });

        assert_eq!(wait_for_enter_from(&mut script, &mut reader).await, WaitOutcome::Continued);
        press_enter.await.unwrap();
        assert!(script.events.is_empty(), "all backend events were drained before Enter");
    }

    #[rstest]
    #[tokio::test(start_paused = true)]
    async fn wait_for_enter_returns_eof_when_input_closes() {
        let mut script = Script::new([at(10, Event::Activated { window: "kate/1" })], [Page::new(
            "kate/1", "notes",
        )]);
        let (writer, reader) = tokio::io::duplex(64);
        let mut reader = BufReader::new(reader);

        let close_input = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop(writer);
        });

        assert_eq!(wait_for_enter_from(&mut script, &mut reader).await, WaitOutcome::Eof);
        close_input.await.unwrap();
        assert!(script.events.is_empty(), "backend events were drained before EOF");
    }

    #[rstest]
    #[tokio::test(start_paused = true)]
    async fn wait_for_enter_shares_one_buf_reader_across_consecutive_prompts() {
        let mut script = Script::new([], [Page::new("kate/1", "notes")]);
        let (mut writer, reader) = tokio::io::duplex(64);
        let mut reader = BufReader::new(reader);

        writer.write_all(b"first\nsecond\n").await.unwrap();
        drop(writer);

        assert_eq!(wait_for_enter_from(&mut script, &mut reader).await, WaitOutcome::Continued);
        assert_eq!(wait_for_enter_from(&mut script, &mut reader).await, WaitOutcome::Continued);
        assert_eq!(wait_for_enter_from(&mut script, &mut reader).await, WaitOutcome::Eof);
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|&name| name.to_owned()).collect()
    }
}
