//! Telling an agent where a resumed session has moved since it last ran.
//!
//! An agent that resumes a session reads its earlier messages as if nothing has changed. The
//! session may have last run on another machine, in another directory or on another git branch,
//! so files and command results in those messages may not match what the agent finds now.
//!
//! Atuin's `SessionStart` hook asks for a [note](for_resume) when an agent resumes a session. The
//! note compares where the session last ran with where it resumes, and the hook gives it to the
//! agent as context that the user doesn't see. Atuin doesn't add the note to the session's
//! transcript, so atuin never syncs it.
//!
//! Where the session last ran comes from the newest row that both the agent's copy here holds and
//! capture stored. A row that the agent wrote as it resumed isn't stored yet, so it doesn't count.
//! For example, Codex writes the first lines of the new turn before it runs the hook. A row of
//! another machine's branch of the session isn't in the copy, so it doesn't count either. When no
//! row is found, there is no note.
//!
//! Unpacking a compressed Codex rollout rewrites Codex's files, which the hook must not do while
//! Codex starts. For a Codex thread with a compressed rollout, the newest row that capture stored
//! of the thread stands in for the copy's row.
//!
//! The note says when the session last ran. Claude Code leaves out context that is the same as
//! context it already gave, so a session that moves back to a place it ran in before still gets a
//! note.
//!
//! Each difference is a `Fact`, and `note` writes the facts as text. A new kind of difference
//! needs a new fact, a check in `facts` and a line in `note`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use atuin_client::ai_session::{
    AiSessionDatabase, HarnessKind, HarnessSession, Message, NativeSessionId, sidecar_path,
};
use atuin_client::settings::Settings;
use atuin_common::harnesstools::AnyHarness;
use atuin_common::harnesstools::sync::SessionSync as _;
use atuin_common::time::{DurationExt as _, TimestampExt as _};
use atuin_domain::record::HostId;
use jiff::Timestamp;

use crate::resume_tui::checkout;

/// How long the hook spends on a note before it gives up. The agent doesn't take the user's
/// first prompt until its `SessionStart` hooks finish.
const GIVE_UP_AFTER: Duration = Duration::from_secs(2);

/// The most characters a note can have. Codex shortens longer hook context to a preview, and
/// Claude Code saves context over 10,000 characters to a file.
const MOST_CHARS: usize = 2_000;

/// How many earlier rows to look through for the directory of a row that names none.
const EARLIER_ROWS: u32 = 50;

/// How many of a session's newest rows to look through for one that the agent's copy holds.
const NEWEST_ROWS: u32 = 5_000;

/// Where a session runs, as far as each part is known.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Place {
    pub host: Option<HostId>,
    pub cwd: Option<PathBuf>,
    pub branch: Option<String>,
}

/// One way in which where a session resumes differs from where it last ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fact<'a> {
    /// The session last ran on another machine.
    OtherMachine,
    /// The session last ran in the directory `was`, and it resumes in `now`.
    Directory {
        was: &'a Path,
        now: &'a Path,
    },
    /// The session was on the git branch `was`, and the checkout it resumes in is on `now`.
    Branch {
        was: &'a str,
        now: &'a str,
    },
}

/// What differs between `last`, where a session last ran, and `here`, where it resumes. A part
/// that either place doesn't know is left out.
pub(crate) fn facts<'a>(last: &'a Place, here: &'a Place) -> Vec<Fact<'a>> {
    let mut facts = Vec::new();
    if last.host.as_ref().zip(here.host.as_ref()).is_some_and(|(was, now)| was != now) {
        facts.push(Fact::OtherMachine);
    }
    // A session that last worked in a subdirectory of where it resumes still finds its paths, so
    // that isn't a move.
    if let Some((was, now)) = last.cwd.as_deref().zip(here.cwd.as_deref())
        && !was.starts_with(now)
    {
        facts.push(Fact::Directory { was, now });
    }
    if let Some((was, now)) = last.branch.as_deref().zip(here.branch.as_deref())
        && was != now
    {
        facts.push(Fact::Branch { was, now });
    }
    facts
}

/// The note that tells the agent about `facts`, and that the session last ran at `ran_at`, as
/// seen at `now`. Returns `None` when there are no facts. A note longer than 2,000 characters is
/// cut short.
pub(crate) fn note(facts: &[Fact<'_>], ran_at: Timestamp, now: Timestamp) -> Option<String> {
    if facts.is_empty() {
        return None;
    }
    let mut lines = vec![
        "[atuin] This session resumes in a different place from where it last ran.".to_owned(),
        format!(
            "It last ran {}, at {}.",
            now.saturating_duration_since(ran_at).display().ago(),
            ran_at.strftime("%Y-%m-%d %H:%M:%S UTC")
        ),
    ];
    for fact in facts {
        lines.push(match fact {
            Fact::OtherMachine => "It last ran on another machine.".to_owned(),
            Fact::Directory { was, now } => format!(
                "It last ran in {}, and it now runs in {}. Paths in earlier messages may refer to \
                 the old directory.",
                was.display(),
                now.display()
            ),
            Fact::Branch { was, now } => {
                format!("It was on git branch `{was}`, and the checkout here is on `{now}`.")
            }
        });
    }
    lines.push(
        "Files, tools and the environment may differ from what earlier messages show, so check \
         them before you rely on earlier results."
            .to_owned(),
    );
    let note = lines.join("\n");
    Some(match note.char_indices().nth(MOST_CHARS - 1) {
        Some((cut, _)) => format!("{}…", &note[..cut]),
        None => note,
    })
}

/// The note for `harness`'s session `id`, which an agent resumes in `cwd` on this machine. Returns
/// `None` when nothing differs, when where the session last ran isn't known, or when finding out
/// takes too long.
pub async fn for_resume(
    settings: &Settings,
    harness: AnyHarness,
    id: &str,
    cwd: &Path,
) -> Option<String> {
    let find = async {
        let db = AiSessionDatabase::open_read_only(sidecar_path(settings)).await.ok()?;
        let (last, ran_at) = last_ran(&db, harness, id).await?;
        let host = match last.host {
            Some(_) => settings.host_id().await.ok(),
            None => None,
        };
        let (_, branch) = checkout(cwd);
        let here = Place {
            host,
            cwd: Some(cwd.to_owned()),
            branch,
        };
        note(&facts(&last, &here), ran_at, Timestamp::now())
    };
    tokio::time::timeout(GIVE_UP_AFTER, find).await.unwrap_or_else(|_| {
        tracing::debug!("finding where the session last ran took too long");
        None
    })
}

/// Where and when `harness`'s session `id` last ran, from the row that the agent's copy goes on
/// from.
async fn last_ran(
    db: &AiSessionDatabase,
    harness: AnyHarness,
    id: &str,
) -> Option<(Place, Timestamp)> {
    let (session, tip) = match harness {
        AnyHarness::Codex(codex) => match codex.local_tip_as_is(id).await {
            Ok(Some(copy)) => {
                let sessions = sessions_of_thread(db, id).await?;
                newest_held(db, &sessions, &copy.known_source_ids).await?
            }
            Ok(None) => newest_of_thread(db, id).await?,
            Err(err) => {
                tracing::debug!(%err, "couldn't read the thread's copy");
                return None;
            }
        },
        _ => {
            let copy = harness
                .local_tip(id)
                .await
                .inspect_err(|err| tracing::debug!(%err, "couldn't read the session's copy"))
                .ok()??;
            let session = HarnessSession {
                harness: HarnessKind::from(&harness),
                session: NativeSessionId::from(id.to_owned()),
            };
            newest_held(db, &[session], &copy.known_source_ids).await?
        }
    };
    let ran_at = tip.timestamp;
    Some((place_of(db, &session, tip).await, ran_at))
}

/// The newest row of `sessions` that capture stored and that is one of `held`, the rows of the
/// agent's copy, with the session that holds it.
async fn newest_held(
    db: &AiSessionDatabase,
    sessions: &[HarnessSession],
    held: &HashSet<String>,
) -> Option<(HarnessSession, Message)> {
    let mut newest: Option<(HarnessSession, Message)> = None;
    for session in sessions {
        let Ok(ids) = db.newest_source_ids(session, NEWEST_ROWS).await else {
            continue;
        };
        let Some(id) = ids.into_iter().find(|id| held.contains(id.as_ref())) else {
            continue;
        };
        let Ok(Some(row)) = db.message(session, &id).await else {
            continue;
        };
        if newest.as_ref().is_none_or(|(_, newest)| row.timestamp > newest.timestamp) {
            newest = Some((session.clone(), row));
        }
    }
    newest
}

/// The newest row that capture stored of Codex thread `thread`, and the session that holds it.
async fn newest_of_thread(
    db: &AiSessionDatabase,
    thread: &str,
) -> Option<(HarnessSession, Message)> {
    let mut newest: Option<(HarnessSession, Message)> = None;
    for handle in sessions_of_thread(db, thread).await? {
        let Ok(Some(last)) = db.last_message(&handle).await else {
            continue;
        };
        if newest.as_ref().is_none_or(|(_, newest)| last.timestamp > newest.timestamp) {
            newest = Some((handle, last));
        }
    }
    newest
}

/// The sessions that capture stored of Codex thread `thread`. Capture stores each rollout of a
/// reverted thread as a session of its own, named `<thread>_<rollout>`.
async fn sessions_of_thread(db: &AiSessionDatabase, thread: &str) -> Option<Vec<HarnessSession>> {
    let segment = format!("{thread}_");
    let sessions = db.sessions_with_id_prefix(thread).await.ok()?;
    Some(
        sessions
            .into_iter()
            .map(|session| session.handle)
            .filter(|handle| {
                let id: &str = handle.session.as_ref();
                handle.harness == HarnessKind::Codex && (id == thread || id.starts_with(&segment))
            })
            .collect(),
    )
}

/// Where `session` ran at its row `tip`. Some agents record the directory and branch only on
/// some rows. For example, Codex records the directory on each turn's context row. When `tip`
/// names no directory, the newest earlier row from the same machine that names one stands in for
/// it, with its branch. A branch is never taken from another row than the directory's, because
/// Codex records a branch only on the session's first row.
async fn place_of(db: &AiSessionDatabase, session: &HarnessSession, tip: Message) -> Place {
    if tip.cwd.is_some() {
        return Place {
            host: tip.host,
            cwd: tip.cwd,
            branch: tip.git_branch,
        };
    }
    let earlier =
        db.messages_with_cwd_until(session, tip.timestamp, EARLIER_ROWS).await.unwrap_or_default();
    let located = earlier.into_iter().find(|row| row.host == tip.host);
    Place {
        host: tip.host,
        cwd: located.as_ref().and_then(|row| row.cwd.clone()),
        branch: located.and_then(|row| row.git_branch),
    }
}

#[cfg(test)]
mod tests;
