//! Recent desktop activity for the prompt of a coding agent, which the prompt hook adds.
//!
//! The hook answers from what the daemon has already stored, and waits at most [`DAEMON_WAIT`]
//! for that answer, so a prompt never waits on the desktop. Each session gets only the activity
//! that began since the session's last summary.

mod state;
mod summary;
#[cfg(test)]
mod tests;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use std::{fmt, io};

use atuin_client::settings::{AppSelection, Settings};
use atuin_common::harnesstools::AnyHarness;
use atuin_common::time::SystemTimeExt as _;
use atuin_daemon::grpc::desktop_capture::pb::RecentActivityReply;
use atuin_daemon::service::ActiveService;
use atuin_daemon::{DesktopCaptureClient, RecentActivityQuery};
use serde::{Serialize, Serializer};
use serde_json::{Value, json};

use self::state::{RecordedItem, STORE_DELAY_MS, State, read_state, state_path, write_state};
pub use self::summary::ActivitySummary;

/// The longest that the hook waits for the daemon, from looking for it to its answer.
pub const DAEMON_WAIT: Duration = Duration::from_millis(300);

/// How a harness reads the context that the prompt hook adds to a prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextOutput {
    /// A `hookSpecificOutput` JSON object in camel case, which Claude Code and Codex read.
    ClaudeJson,
    /// A `hook_specific_output` JSON object in snake case, which Mistral Vibe reads.
    VibeJson,
    /// An `additionalContext` key at the top of a JSON object, which GitHub Copilot CLI reads.
    TopLevelJson,
    /// The summary as plain text, which Kiro and the hook plugins take as it is.
    PlainText,
}

/// Returns how `harness` reads prompt context, or `None` when Atuin's prompt hook doesn't add
/// context to its prompts.
#[must_use]
pub const fn context_output(harness: AnyHarness) -> Option<ContextOutput> {
    match harness {
        AnyHarness::ClaudeCode(_) | AnyHarness::Codex(_) => Some(ContextOutput::ClaudeJson),
        AnyHarness::Vibe(_) => Some(ContextOutput::VibeJson),
        AnyHarness::Copilot(_) => Some(ContextOutput::TopLevelJson),
        AnyHarness::Kiro(_)
        | AnyHarness::Hermes(_)
        | AnyHarness::Pi(_)
        | AnyHarness::Amp(_)
        | AnyHarness::Opencode(_) => Some(ContextOutput::PlainText),
        AnyHarness::Grok(_) | AnyHarness::Antigravity(_) | AnyHarness::Autolith(_) => None,
    }
}

/// Returns whether the current settings allow querying the daemon for prompt context.
fn should_query(settings: &Settings) -> bool {
    settings.desktop_capture.enabled
        && settings.desktop_capture.selection() != AppSelection::None
        && settings.desktop_capture.hook_minutes > 0
}

/// Asks the daemon what happened on the desktop since the session's last summary, or in the last
/// `hook_minutes`, whichever is later.
///
/// Returns `None` when capture is off or doesn't select any apps, when `hook_minutes` is 0, when
/// the daemon does not answer in time, or when nothing new happened.
pub async fn recent_activity(settings: &Arc<Settings>, session: &str) -> Option<ActivitySummary> {
    if !should_query(settings) {
        return None;
    }
    let path = state_path(session);
    recent_activity_with_state(settings, path.as_deref()).await
}

/// [`recent_activity`], keeping what the session's last summary showed in the file `state`. A
/// session without a state file gets every item each time.
async fn recent_activity_with_state(
    settings: &Arc<Settings>,
    state: Option<&Path>,
) -> Option<ActivitySummary> {
    if !should_query(settings) {
        return None;
    }
    let now_ms = SystemTime::now().saturating_unix_millis();
    // A state from the future comes from a clock that moved back. Such a state would hold back
    // every item until the clock catches up.
    let earlier = state.and_then(read_state).filter(|state| state.at_ms <= now_ms);
    let look_back_ms = i64::from(settings.desktop_capture.hook_minutes).saturating_mul(60_000);
    let since_ms = now_ms
        .saturating_sub(look_back_ms)
        .max(0)
        .max(earlier.as_ref().map_or(0, State::earliest_new_ms));

    let ask = ask(Arc::clone(settings), since_ms);
    let reply = match tokio::time::timeout(DAEMON_WAIT, ask).await {
        Ok(Ok(reply)) => reply,
        Ok(Err(err)) => {
            tracing::debug!(%err, "no recent desktop activity for the prompt");
            return None;
        }
        Err(_) => {
            tracing::debug!("the daemon did not answer in time for the prompt");
            return None;
        }
    };
    if !reply.capture_running {
        return None;
    }

    let Some(built) =
        ActivitySummary::build(reply, earlier.as_ref(), settings.timezone.time_zone())
    else {
        // Advance `at_ms` so follow-up prompts do not keep scanning the full `hook_minutes`
        // window when nothing new happened.
        if let Some(state) = state
            && earlier
                .as_ref()
                .is_none_or(|earlier| now_ms.saturating_sub(earlier.at_ms) >= STORE_DELAY_MS)
            && let Err(err) = write_state(state, now_ms, earlier.as_ref(), std::iter::empty())
        {
            tracing::debug!(
                %err,
                path = %state.display(),
                "could not advance the prompt summary watermark"
            );
        }
        return None;
    };

    if let Some(state) = state {
        let recorded = built
            .overflow
            .iter()
            .map(|shown| RecordedItem {
                at_ms: shown.at_ms,
                key: &shown.key,
            })
            .chain(built.summary.recorded_items());
        if let Err(err) = write_state(state, now_ms, earlier.as_ref(), recorded) {
            tracing::debug!(%err, path = %state.display(), "could not keep what the summary showed");
        }
    }
    Some(built.summary)
}

/// Asks the daemon for the activity since `since_ms`.
async fn ask(settings: Arc<Settings>, since_ms: i64) -> eyre::Result<RecentActivityReply> {
    // Looking for the daemon reads its pidfile under a lock, which blocks. The lookup runs off the
    // runtime, so the timeout around this call also bounds that wait.
    let address =
        tokio::task::spawn_blocking(move || ActiveService::locate(&settings.daemon)).await??;
    let mut client = DesktopCaptureClient::new(address).await?;
    Ok(client.recent_activity(RecentActivityQuery { since_ms }).await?)
}

/// Writes `summary` in the format that `output` names.
pub fn write_context(
    output: ContextOutput,
    summary: &ActivitySummary,
    out: &mut impl io::Write,
) -> io::Result<()> {
    match output {
        ContextOutput::ClaudeJson => write_json(
            &ClaudeOutput {
                hook_specific_output: ClaudeContext {
                    hook_event_name: "UserPromptSubmit",
                    additional_context: summary,
                },
            },
            out,
        ),
        ContextOutput::VibeJson => write_json(
            &VibeOutput {
                hook_specific_output: VibeContext {
                    additional_context: summary,
                },
            },
            out,
        ),
        ContextOutput::TopLevelJson => write_json(
            &TopLevelOutput {
                additional_context: summary,
            },
            out,
        ),
        ContextOutput::PlainText => writeln!(out, "{summary}"),
    }
}

/// Adds `summary` to `answer`, Atuin Interrupt's answer to the same prompt, ahead of the context
/// that `answer` holds, for a harness that reads prompt context as `output`.
///
/// Only Claude Code and Codex ask for both answers in one call, so `answer` stays as it is for
/// any other `output`.
pub fn add_to_interrupt_answer(
    output: ContextOutput,
    summary: &ActivitySummary,
    answer: &mut Value,
) {
    if output != ContextOutput::ClaudeJson {
        tracing::debug!(?output, "no room for the prompt's context in Interrupt's answer");
        return;
    }
    let Some(answer) = answer.as_object_mut() else {
        return;
    };
    let specific = answer
        .entry("hookSpecificOutput")
        .or_insert_with(|| json!({"hookEventName": "UserPromptSubmit"}));
    let Some(specific) = specific.as_object_mut() else {
        return;
    };
    let mut context = summary.to_string();
    if let Some(theirs) = specific.get("additionalContext").and_then(Value::as_str)
        && !theirs.is_empty()
    {
        context.push_str("\n\n");
        context.push_str(theirs);
    }
    specific.insert("additionalContext".to_owned(), Value::String(context));
}

/// Writes `value` as one line of JSON. The line goes out whole or not at all, because the
/// harness would show the user an error for half a JSON.
fn write_json(value: &impl Serialize, out: &mut impl io::Write) -> io::Result<()> {
    let mut json = serde_json::to_vec(value)?;
    json.push(b'\n');
    out.write_all(&json)
}

/// What Claude Code and Codex read from a `UserPromptSubmit` hook's standard output.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeOutput<'a> {
    hook_specific_output: ClaudeContext<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeContext<'a> {
    hook_event_name: &'static str,
    #[serde(serialize_with = "serialize_display")]
    additional_context: &'a ActivitySummary,
}

/// What GitHub Copilot CLI reads from a `UserPromptSubmit` hook's standard output.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TopLevelOutput<'a> {
    #[serde(serialize_with = "serialize_display")]
    additional_context: &'a ActivitySummary,
}

/// What Mistral Vibe reads from a `pre_agent` hook's standard output.
#[derive(Serialize)]
struct VibeOutput<'a> {
    hook_specific_output: VibeContext<'a>,
}

#[derive(Serialize)]
struct VibeContext<'a> {
    #[serde(serialize_with = "serialize_display")]
    additional_context: &'a ActivitySummary,
}

fn serialize_display<S: Serializer>(
    value: &impl fmt::Display,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}
