//! Recent desktop activity for the prompt of a coding agent, which Claude Code's prompt hook
//! adds.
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

use self::state::{RecordedItem, STORE_DELAY_MS, State, read_state, state_path, write_state};
pub use self::summary::ActivitySummary;

/// The longest that the hook waits for the daemon, from looking for it to its answer.
pub const DAEMON_WAIT: Duration = Duration::from_millis(300);

/// Returns whether Atuin's prompt hook supports injecting desktop activity context into `harness`.
#[must_use]
pub const fn supports(harness: AnyHarness) -> bool {
    matches!(harness, AnyHarness::ClaudeCode(_))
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

/// Writes `summary` as the context that `harness` adds to the prompt.
pub fn write_context(
    harness: AnyHarness,
    summary: &ActivitySummary,
    out: &mut impl io::Write,
) -> io::Result<()> {
    if !supports(harness) {
        // TODO: Codex sends `UserPromptSubmit` in the shared wire format, but the repo documents
        // neither the output that Codex reads context from nor the trust hash of a hook entry
        // without a matcher (`codex::hook_trust` hashes only the Bash entries). Add Codex to
        // `supports` and `write_context`, and register its event in its installer, once both are
        // known.
        return Ok(());
    }
    match harness {
        AnyHarness::ClaudeCode(_) => {
            let output = ClaudeOutput {
                hook_specific_output: ClaudeContext {
                    hook_event_name: "UserPromptSubmit",
                    additional_context: summary,
                },
            };
            // Whole or not at all: Claude Code would show the user an error for half a JSON.
            let mut json = serde_json::to_vec(&output)?;
            json.push(b'\n');
            out.write_all(&json)
        }
        _ => Ok(()),
    }
}

/// What Claude Code reads from a `UserPromptSubmit` hook's standard output.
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

fn serialize_display<S: Serializer>(
    value: &impl fmt::Display,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}
