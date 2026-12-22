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
//! Where the session last ran comes from the row that the agent's copy here goes on from, as
//! capture stored it. Codex writes the first lines of the new turn before it runs the hook, so
//! for Codex that row is the last one before the turn that Codex is running. Unpacking a
//! compressed Codex rollout rewrites Codex's files, which the hook must not do while Codex starts,
//! so a Codex thread with a compressed rollout gets no note. When capture hasn't stored the row,
//! there is no note either.
//!
//! The note says when the session last ran. Claude Code leaves out context that is the same as
//! context it already gave, so a session that moves back to a place it ran in before still gets a
//! note.
//!
//! Each difference is a `Fact`, and `note` writes the facts as text. A new kind of difference
//! needs a new fact, a check in `facts` and a line in `note`.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use atuin_client::ai_session::{
    AiSessionDatabase, HarnessKind, HarnessSession, Message, NativeSessionId, SourceId,
    sidecar_path,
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
    let owned = id.to_owned();
    let (session, tip) = if let AnyHarness::Codex(codex) = harness {
        let tip = on_own_thread(move || async move { codex.resumed_tip(&owned).await })
            .await?
            .inspect_err(|err| tracing::debug!(%err, "couldn't read the thread's copy"))
            .ok()??;
        row_of_thread(db, id, &SourceId::from(tip)).await?
    } else {
        let copy = on_own_thread(move || async move { harness.local_tip(&owned).await })
            .await?
            .inspect_err(|err| tracing::debug!(%err, "couldn't read the session's copy"))
            .ok()??;
        let session = HarnessSession {
            harness: HarnessKind::from(&harness),
            session: NativeSessionId::from(id.to_owned()),
        };
        let tip = db.message(&session, &SourceId::from(copy.tip_source_id?)).await.ok()??;
        (session, tip)
    };
    let ran_at = tip.timestamp;
    Some((place_of(db, &session, tip).await, ran_at))
}

/// What the future that `work` makes gives, run on a thread of its own. Reading an agent's copy
/// waits on the disk without yielding, so the hook's time limit holds only when the read runs on
/// another thread.
async fn on_own_thread<F, Fut, T>(work: F) -> Option<T>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = T>,
    T: Send + 'static,
{
    let (sent, received) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
        if let Ok(runtime) = runtime {
            let _ = sent.send(runtime.block_on(work()));
        }
    });
    received.await.ok()
}

/// The row that capture stored as `source_id` of Codex thread `thread`, and the session that
/// holds it. Capture stores each rollout of a reverted thread as a session of its own, named
/// `<thread>_<rollout>`, so the row may be in any of them.
async fn row_of_thread(
    db: &AiSessionDatabase,
    thread: &str,
    source_id: &SourceId,
) -> Option<(HarnessSession, Message)> {
    let segment = format!("{thread}_");
    for session in db.sessions_with_id_prefix(thread).await.ok()? {
        let handle = session.handle;
        let id: &str = handle.session.as_ref();
        if handle.harness != HarnessKind::Codex || (id != thread && !id.starts_with(&segment)) {
            continue;
        }
        if let Ok(Some(row)) = db.message(&handle, source_id).await {
            return Some((handle, row));
        }
    }
    None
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
