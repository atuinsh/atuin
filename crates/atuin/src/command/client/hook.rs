use std::io::Read;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use atuin_client::history::{AuthorKind, HistoryId};
use atuin_client::settings::Settings;
use atuin_common::harnesstools::{AnyHarness, Harness, codex};
use atuin_common::path::PathBufExt as _;
use clap::{Parser, Subcommand};
use eyre::Result;
use tracing::instrument;

use super::history;

mod event;
#[cfg(feature = "daemon")]
mod interrupt;
#[cfg(feature = "desktop-capture")]
mod prompt_context;
mod wire;

use event::HookEvent;

use crate::i18n::fl;

#[derive(Parser, Debug)]
#[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
pub struct Cmd {
    #[command(subcommand)]
    moved: Option<Moved>,

    #[arg(value_name = "AGENT", required = true, help = fl!("arg-hook-agent"))]
    agent: Option<String>,
}

/// What `atuin hook` did before setup did it, kept so that the scripts still running it say what
/// to run instead.
#[derive(Subcommand, Debug)]
enum Moved {
    #[command(hide = true)]
    Install {
        agent: String,
    },
}

impl Cmd {
    pub async fn run(self, settings: &Arc<Settings>) -> Result<()> {
        match (self.moved, self.agent) {
            (Some(Moved::Install { agent }), _) => Err(super::setup::moved_here(
                "atuin hook install",
                &format!("--agent-history --agents {agent}"),
            )),
            (None, Some(agent)) => handle(&agent, settings).await,
            (None, None) => Err(eyre::eyre!("name the agent whose hook this is")),
        }
    }
}

fn id_file_path(tool_use_id: &str) -> PathBuf {
    std::env::temp_dir().joined(format!("atuin-hook-{tool_use_id}"))
}

/// The history entry a command's start opened, which only its end (or cancel) reads.
fn take_history_id(tool_use_id: &str) -> Option<HistoryId> {
    let id_path = id_file_path(tool_use_id);
    let history_id = std::fs::read_to_string(&id_path).ok()?;
    let _ = std::fs::remove_file(&id_path);
    HistoryId::from_str(history_id.trim()).ok()
}

/// Grok Build executes Claude Code hooks from `~/.claude/settings.json` when Claude compatibility
/// is enabled, setting `GROK_HOOK_EVENT` in the environment of every hook it runs. When a
/// native `grok` hook is installed too, skip `atuin hook claude-code` so the two hooks do not
/// record duplicates or race on `$TMPDIR/atuin-hook-<tool_use_id>`; otherwise keep the event and
/// attribute it to `grok`.
fn resolve_hook_author(harness_name: &str) -> Option<&str> {
    let inside_grok = harness_name == "claude-code"
        && atuin_common::env::var_nonempty("GROK_HOOK_EVENT").is_some();
    resolve_hook_author_with(
        harness_name,
        inside_grok,
        inside_grok && atuin_common::harnesstools::grok::has_installed_hooks(),
    )
}

fn resolve_hook_author_with(
    harness_name: &str,
    inside_grok: bool,
    grok_hook_installed: bool,
) -> Option<&str> {
    if harness_name == "claude-code" && inside_grok {
        return (!grok_hook_installed).then_some("grok");
    }
    Some(harness_name)
}

#[instrument(level = "trace", skip_all, err(level = "debug"))]
#[expect(clippy::too_many_lines, reason = "one match handles every hook event")]
async fn handle(agent_name: &str, settings: &Arc<Settings>) -> Result<()> {
    let harness = AnyHarness::from_name(agent_name)?;

    // Read whatever the hook is skipped for, so the agent's write of the event never fails.
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;

    // Never recurse or pollute history when invoked inside a background judge subprocess!
    #[cfg(feature = "daemon")]
    if interrupt::is_evaluator_subprocess() {
        if interrupt::InterruptHarness::from_any(harness).is_some() {
            print!("{{}}");
        }
        return Ok(());
    }

    let Some(author) = resolve_hook_author(harness.name()) else {
        return Ok(());
    };

    if input.trim().is_empty() {
        #[cfg(feature = "daemon")]
        if interrupt::InterruptHarness::from_any(harness).is_some()
            && interrupt::is_interrupt_opted_in(settings)
        {
            print!("{{}}");
        }
        return Ok(());
    }

    let event = HookEvent::from_json_str(&input, harness)?;
    let asks = Asks::of(harness, event.as_ref(), &input);
    let mut prompt_session = None;
    let mut start_note = None;
    match event {
        Some(HookEvent::Start {
            command,
            intent,
            tool_use_id,
            cwd,
            at,
        }) => {
            if let Some(history_id) = history::start_history_entry(
                settings,
                &command,
                Some(author),
                Some(AuthorKind::Agent),
                intent.as_deref(),
                cwd.as_deref(),
                at,
            )
            .await?
            {
                std::fs::write(id_file_path(&tool_use_id), history_id.to_string())?;
            }
        }
        Some(HookEvent::End {
            tool_use_id,
            exit,
            transcript,
            duration,
        }) => {
            let exit = exit
                .or_else(|| {
                    let transcript =
                        transcript.filter(|_| matches!(harness, AnyHarness::Codex(_)))?;
                    codex::session::command_exit_code(&transcript, &tool_use_id)
                })
                .unwrap_or(0);
            if let Some(history_id) = take_history_id(&tool_use_id)
                && let Err(e) =
                    history::end_history_entry(settings, history_id, exit, duration).await
            {
                tracing::error!(error = %e);
            }
        }
        Some(HookEvent::Cancel { tool_use_id }) => {
            if let Some(history_id) = take_history_id(&tool_use_id)
                && let Err(e) = history::cancel_history_entry(settings, history_id).await
            {
                tracing::error!(error = %e);
            }
        }
        Some(HookEvent::SessionStart {
            session_id,
            cwd,
            resumed,
        }) => {
            start_note = session_start(settings, author, session_id, &cwd, resumed).await;
        }
        // Grok Build runs Claude Code's hooks too, and Grok Build's handling of prompt output is
        // undocumented, so only the invoked harness itself receives prompt context.
        Some(HookEvent::PromptSubmitted { session_id })
            if author == harness.name() && asks != Asks::Interrupt =>
        {
            prompt_session = Some(session_id);
        }
        Some(HookEvent::PromptSubmitted { .. }) | None => {}
    }

    #[cfg(feature = "daemon")]
    let interrupt = match interrupt::InterruptHarness::from_any(harness) {
        Some(irq_harness)
            if asks != Asks::DesktopContext && interrupt::is_interrupt_opted_in(settings) =>
        {
            Some(interrupt::handle_hook(irq_harness, &input, settings).await)
        }
        _ => None,
    };
    #[cfg(not(feature = "daemon"))]
    let interrupt = None;
    let answer = with_resume_note(interrupt, start_note);

    write_answer(harness, settings, prompt_session.as_deref(), answer).await;
    Ok(())
}

/// Which of the hook's answers a call of `atuin hook` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asks {
    Everything,
    /// Only the recent desktop activity for a prompt.
    DesktopContext,
    /// Only Atuin Interrupt's answer.
    Interrupt,
}

impl Asks {
    /// What the hook's `input` from `harness`, which reads as `event`, asks for.
    ///
    /// opencode's plugin asks for desktop context and for Atuin Interrupt in separate calls,
    /// because the plugin reads the context as plain text and Interrupt's answer as JSON. Only
    /// the call for Interrupt carries the prompt. Every other harness asks for both in one call.
    fn of(harness: AnyHarness, event: Option<&HookEvent>, input: &str) -> Self {
        /// The part of a prompt event that tells opencode's two calls apart.
        #[derive(serde::Deserialize)]
        struct PromptEvent {
            prompt: Option<serde::de::IgnoredAny>,
        }

        if !matches!(harness, AnyHarness::Opencode(_))
            || !matches!(event, Some(HookEvent::PromptSubmitted { .. }))
        {
            return Self::Everything;
        }
        match serde_json::from_str::<PromptEvent>(input) {
            Ok(PromptEvent { prompt: Some(_) }) => Self::Interrupt,
            _ => Self::DesktopContext,
        }
    }
}

/// Prints the hook's answer: Atuin Interrupt's `interrupt` answer, together with the recent
/// desktop activity for the prompt of `prompt_session` when the user submitted a prompt. A hook
/// that fails shows the user an error, so a failed write adds nothing, quietly.
#[cfg(feature = "desktop-capture")]
async fn write_answer(
    harness: AnyHarness,
    settings: &Arc<Settings>,
    prompt_session: Option<&str>,
    interrupt: Option<serde_json::Value>,
) {
    use std::io::Write as _;

    let context = match (prompt_session, prompt_context::context_output(harness)) {
        (Some(session), Some(output)) => prompt_context::recent_activity(settings, session)
            .await
            .map(|summary| (output, summary)),
        _ => None,
    };
    let mut out = std::io::stdout().lock();
    let written = match (context, interrupt) {
        (Some((output, summary)), None) => {
            prompt_context::write_context(output, &summary, &mut out)
        }
        (Some((output, summary)), Some(mut answer)) => {
            prompt_context::add_to_interrupt_answer(output, &summary, &mut answer);
            write!(out, "{answer}")
        }
        (None, Some(answer)) => write!(out, "{answer}"),
        (None, None) => Ok(()),
    };
    if let Err(err) = written {
        tracing::debug!(%err, "could not write the hook's answer");
    }
}

/// Prints Atuin Interrupt's `interrupt` answer, because this build doesn't include desktop
/// capture.
#[cfg(not(feature = "desktop-capture"))]
#[expect(clippy::unused_async, reason = "matches the desktop capture build")]
async fn write_answer(
    _harness: AnyHarness,
    _settings: &Arc<Settings>,
    _prompt_session: Option<&str>,
    interrupt: Option<serde_json::Value>,
) {
    if let Some(answer) = interrupt {
        print!("{answer}");
    }
}

/// Tell the daemon that `author`'s session `id` started in `dir`. A daemon that doesn't hear of it
/// only learns of the session at its first message, so this never fails the agent's start.
#[cfg(feature = "daemon")]
async fn session_started(settings: &Settings, author: &str, id: String, dir: &Path) {
    use atuin_client::ai_session::{HarnessKind, HarnessSession, NativeSessionId};

    let Ok(harness) = AnyHarness::from_name(author) else {
        return;
    };
    let thread = HarnessSession {
        harness: HarnessKind::from(&harness),
        session: NativeSessionId::from(id),
    };
    if let Err(err) = super::daemon::thread_started(settings, thread, dir).await {
        tracing::warn!(?err, "the daemon didn't hear that a session started");
    }
}

/// Without a daemon, nothing hears of a session until its first message.
#[cfg(not(feature = "daemon"))]
async fn session_started(_settings: &Settings, _author: &str, _id: String, _dir: &Path) {}

/// The note that tells `author`'s resumed session `id` how `dir` differs from where the session
/// last ran, when the session moved. Only Claude Code and Codex read `SessionStart` context, so
/// other agents get no note.
async fn resume_note(settings: &Settings, author: &str, id: &str, dir: &Path) -> Option<String> {
    let harness = AnyHarness::from_name(author).ok()?;
    if !matches!(harness, AnyHarness::ClaudeCode(_) | AnyHarness::Codex(_)) {
        return None;
    }
    atuin_ai::resume_note::for_resume(settings, harness, id, dir).await
}

/// Tells the daemon that `author`'s session `id` started in `dir`, and returns the note for the
/// agent when the session was `resumed` and has moved since it last ran.
async fn session_start(
    settings: &Settings,
    author: &str,
    id: String,
    dir: &Path,
    resumed: bool,
) -> Option<String> {
    // The note's lookups make a large future, so it is boxed to keep every hook's future small.
    let note = Box::pin(async {
        if resumed {
            resume_note(settings, author, &id, dir).await
        } else {
            None
        }
    });
    let (note, ()) = tokio::join!(note, session_started(settings, author, id.clone(), dir));
    note
}

/// Atuin Interrupt's `answer` with `note` added as `SessionStart` context for the agent, after
/// any context that the answer already gives. The agent reads one JSON answer from the hook, so
/// the note can't be written on its own.
fn with_resume_note(
    answer: Option<serde_json::Value>,
    note: Option<String>,
) -> Option<serde_json::Value> {
    let Some(note) = note else {
        return answer;
    };
    let mut answer = answer.unwrap_or_else(|| serde_json::json!({}));
    let specific = answer.as_object_mut().map(|answer| {
        answer
            .entry("hookSpecificOutput")
            .or_insert_with(|| serde_json::json!({"hookEventName": "SessionStart"}))
    });
    if let Some(specific) = specific.and_then(serde_json::Value::as_object_mut) {
        let mut context = specific
            .get("additionalContext")
            .and_then(serde_json::Value::as_str)
            .filter(|theirs| !theirs.is_empty())
            .map(|theirs| format!("{theirs}\n\n"))
            .unwrap_or_default();
        context.push_str(&note);
        specific.insert("additionalContext".to_owned(), serde_json::Value::String(context));
    }
    Some(answer)
}

#[cfg(test)]
mod tests {
    use atuin_client::history::is_known_agent;
    use clap::Parser;
    use rstest::rstest;

    use super::*;

    /// opencode's prompt event asks for Interrupt only when it carries the prompt, and for
    /// desktop context otherwise. Every other event asks for everything.
    #[rstest]
    #[case::opencode_interrupt(
        "opencode",
        r#"{"hook_event_name": "UserPromptSubmit", "session_id": "s", "prompt": "hi"}"#,
        Asks::Interrupt
    )]
    #[case::opencode_desktop_context(
        "opencode",
        r#"{"hook_event_name": "UserPromptSubmit", "session_id": "s", "cwd": "/w"}"#,
        Asks::DesktopContext
    )]
    #[case::opencode_tool(
        "opencode",
        r#"{"hook_event_name": "PreToolUse", "session_id": "s", "cwd": "/w"}"#,
        Asks::Everything
    )]
    #[case::claude_code_prompt(
        "claude-code",
        r#"{"hook_event_name": "UserPromptSubmit", "session_id": "s", "prompt": "hi"}"#,
        Asks::Everything
    )]
    fn what_a_hook_call_asks_for(#[case] agent: &str, #[case] input: &str, #[case] asks: Asks) {
        let harness = AnyHarness::from_name(agent).unwrap();
        let event = HookEvent::from_json_str(input, harness).unwrap();
        assert_eq!(Asks::of(harness, event.as_ref(), input), asks);
    }

    /// An agent's hook parses, and so does the install setup took over, to say what to run.
    #[rstest]
    #[case::hook(&["hook", "codex"], None, Some("codex"))]
    #[case::moved_install(&["hook", "install", "codex"], Some("codex"), None)]
    fn parse_hook_agent_command(
        #[case] args: &[&str],
        #[case] moved: Option<&str>,
        #[case] agent: Option<&str>,
    ) {
        let cmd = Cmd::try_parse_from(args).unwrap();
        let installs = cmd.moved.map(|Moved::Install { agent }| agent);
        assert_eq!((installs.as_deref(), cmd.agent.as_deref()), (moved, agent));
    }

    /// A harness whose author is missing from `KNOWN_AGENTS` would be installable
    /// but invisible to `$all-agent`, and would pollute `$all-user` with its commands.
    #[rstest]
    fn every_harness_author_is_a_known_agent() {
        for harness in AnyHarness::all() {
            assert!(
                is_known_agent(harness.name()),
                "{} is missing from KNOWN_AGENTS",
                harness.name()
            );
        }
    }

    #[rstest]
    #[case::claude_outside_grok("claude-code", false, false, Some("claude-code"))]
    #[case::claude_inside_grok_without_grok_hook("claude-code", true, false, Some("grok"))]
    #[case::claude_inside_grok_with_grok_hook("claude-code", true, true, None)]
    #[case::grok_own_hook("grok", true, true, Some("grok"))]
    #[case::codex_own_hook("codex", true, false, Some("codex"))]
    fn resolves_inherited_claude_hook_inside_grok(
        #[case] harness_name: &str,
        #[case] inside_grok: bool,
        #[case] grok_hook_installed: bool,
        #[case] expected: Option<&str>,
    ) {
        assert_eq!(
            resolve_hook_author_with(harness_name, inside_grok, grok_hook_installed),
            expected
        );
    }

    /// The note is `SessionStart` context, the shape that Claude Code and Codex read it from, and
    /// follows any context that Atuin Interrupt's answer already gives.
    #[rstest]
    #[case::alone(None, "moved")]
    #[case::after_an_empty_answer(Some(serde_json::json!({})), "moved")]
    #[case::after_interrupt(
        Some(serde_json::json!({
            "hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": "hi"},
        })),
        "hi\n\nmoved"
    )]
    fn the_resume_note_is_session_start_context(
        #[case] answer: Option<serde_json::Value>,
        #[case] context: &str,
    ) {
        assert_eq!(
            with_resume_note(answer, Some("moved".to_owned())),
            Some(serde_json::json!({
                "hookSpecificOutput": {
                    "hookEventName": "SessionStart",
                    "additionalContext": context,
                },
            })),
        );
    }

    /// Without a note, Atuin Interrupt's answer goes out as it is.
    #[rstest]
    #[case::no_answer(None)]
    #[case::an_answer(Some(serde_json::json!({})))]
    fn no_note_leaves_the_answer_alone(#[case] answer: Option<serde_json::Value>) {
        assert_eq!(with_resume_note(answer.clone(), None), answer);
    }
}
