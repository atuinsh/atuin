//! Resolve a deletion against one listing. Only the selected identities cross the sync boundary.

use std::collections::{BTreeSet, HashSet};
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;

use atuin_client::ai_session::{
    AtuinSessionId, HarnessKind, HarnessSession, Session, SessionFilter,
};
use atuin_common::path::AbsPathBuf;
use atuin_common::userio::confirm::{Answer, confirm};
use atuin_daemon::AiClient;
use clap::{ArgGroup, Args};
use eyre::{Result, ensure};
use jiff::Timestamp;

use super::{HarnessArg, harness_name, one_line, select_candidates, select_session, title_of};

#[derive(Args, Debug)]
#[command(group(
    ArgGroup::new("selection")
        .required(true)
        .multiple(true)
        .args(["ids", "workspace", "harness", "before", "all"])
))]
pub struct Delete {
    /// One or more ids from `atuin threads list`, harness ids, or `latest`.
    #[arg(value_name = "ID|latest", conflicts_with_all = ["workspace", "harness", "before", "all"])]
    ids: Vec<String>,

    /// Delete just this message from one thread. Use the id from `atuin threads show`.
    #[arg(long, value_name = "ID", requires = "ids")]
    message: Option<String>,

    /// Select threads whose working directory is at or under this directory.
    #[arg(long, value_name = "DIR")]
    workspace: Option<PathBuf>,

    /// Select threads from this agent.
    #[arg(long)]
    harness: Option<HarnessArg>,

    /// Select threads last active before this RFC 3339 timestamp.
    #[arg(long, value_name = "TIME")]
    before: Option<Timestamp>,

    /// Select every thread currently in the listing.
    #[arg(long, conflicts_with_all = ["workspace", "harness", "before"])]
    all: bool,

    /// Show what would be deleted and exit without making changes.
    #[arg(long)]
    dry_run: bool,

    /// Skip confirmation. Required without a terminal.
    #[arg(short = 'y', long, conflicts_with = "dry_run")]
    yes: bool,
}

impl Delete {
    pub(super) async fn run(self, client: &mut AiClient) -> Result<()> {
        ensure!(
            self.message.is_none() || self.ids.len() == 1,
            "--message needs exactly one thread"
        );
        let filter = SessionFilter {
            workspace: self
                .workspace
                .map(|dir| {
                    AbsPathBuf::from_current_dir(dir)
                        .map(|dir| dir.normalize_lexically().into_path_buf())
                })
                .transpose()?,
            harness: self.harness.map(HarnessKind::from),
            ..SessionFilter::default()
        };
        let selector = match self.ids.as_slice() {
            [id] => Some(id.as_str()),
            _ => None,
        };
        let sessions = super::listing(client, &filter, selector).await?;
        let selected = selection(&sessions, &self.ids, self.before)?;
        if selected.is_empty() {
            writeln!(io::stdout(), "No matching threads.")?;
            return Ok(());
        }
        let handles: Vec<HarnessSession> = selected.iter().map(|s| s.handle.clone()).collect();
        let message = self.message.as_deref();
        let target = match message {
            Some(id) => format!("message {id} in thread {}", selected[0].atuin_id.short()),
            None if selected.len() == 1 => format!("thread {}", selected[0].atuin_id.short()),
            None => format!("{} threads", selected.len()),
        };
        let resolved = if self.yes {
            self.message
        } else {
            let exact = client.delete_sessions(&handles, message, true).await?;
            ensure!(
                message.is_none() || exact.is_some(),
                "the daemon could not resolve the message"
            );
            if self.dry_run {
                let mut out = io::stdout().lock();
                preview(&mut out, &selected)?;
                writeln!(out, "Would delete {target}.")?;
                return Ok(());
            }
            ensure!(
                io::stdin().is_terminal() && io::stderr().is_terminal(),
                "use --dry-run to preview the selection or --yes to delete without a terminal"
            );
            let mut out = io::stderr().lock();
            preview(&mut out, &selected)?;
            writeln!(
                out,
                "Deletion syncs with personal Threads. Agent files and Hub copies remain."
            )?;
            if message.is_none() {
                writeln!(out, "Atuin will also ignore future messages in these threads.")?;
            }
            if confirm(io::stdin().lock(), &mut out, format!("Delete {target}?"), Answer::No)?
                == Answer::No
            {
                writeln!(out, "Nothing deleted.")?;
                return Ok(());
            }
            exact
        };
        client.delete_sessions(&handles, resolved.as_deref(), false).await?;
        writeln!(io::stdout(), "Deleted {target}.")?;
        Ok(())
    }
}

/// For a destructive operation an exact native id must not hide somebody else's displayed id.
fn select<'a>(
    mut candidates: impl Iterator<Item = &'a Session> + Clone,
    id: &str,
) -> Result<HarnessSession> {
    let handle = select_candidates(candidates.clone(), id)?;
    ensure!(
        id.len() != AtuinSessionId::SHORT_LEN
            || !candidates.any(|s| s.handle != handle && s.atuin_id.has_suffix(id)),
        "id {id} matches more than one thread, use its full Atuin id"
    );
    Ok(handle)
}

pub(super) fn selection<'a>(
    sessions: &'a [Session],
    ids: &[String],
    before: Option<Timestamp>,
) -> Result<Vec<&'a Session>> {
    if ids.is_empty() {
        return Ok(sessions.iter().filter(|s| before.is_none_or(|t| s.updated_at < t)).collect());
    }
    let mut handles = HashSet::new();
    if let [id] = ids {
        handles.insert(select(sessions.iter(), id)?);
    } else {
        // Index the listing once for a batch of ids. Reversing the Atuin id turns a suffix
        // lookup into a prefix lookup too. The ordinary selector still decides exact matches,
        // case sensitivity and ambiguity among the candidates.
        let mut keys = Vec::with_capacity(3 * sessions.len());
        for (i, session) in sessions.iter().enumerate() {
            let id = session.atuin_id.to_string();
            keys.push((session.handle.session.as_ref().to_ascii_lowercase(), i));
            keys.push((id.chars().rev().collect(), i));
            keys.push((id, i));
        }
        keys.sort_unstable();
        for id in ids {
            if id.eq_ignore_ascii_case("latest") {
                handles.insert(select_session(sessions, id)?);
                continue;
            }
            let mut rows = BTreeSet::new();
            let mut include = |key: &str| {
                let start = keys.partition_point(|(k, _)| k.as_str() < key);
                rows.extend(
                    keys[start..].iter().take_while(|(k, _)| k.starts_with(key)).map(|&(_, i)| i),
                );
            };
            let lower = id.to_ascii_lowercase();
            include(&lower);
            if let Ok(full) = id.parse::<AtuinSessionId>() {
                include(&full.to_string());
            } else if AtuinSessionId::is_suffix(id) {
                include(&lower.chars().rev().collect::<String>());
            }
            let candidates = rows.iter().map(|&i| &sessions[i]);
            handles.insert(select(candidates, id)?);
        }
    }
    Ok(sessions.iter().filter(|s| handles.contains(&s.handle)).collect())
}

fn preview(out: &mut impl Write, sessions: &[&Session]) -> io::Result<()> {
    for session in sessions {
        writeln!(
            out,
            "{}  {:<12}  {}",
            session.atuin_id.short(),
            harness_name(session.handle.harness),
            one_line(title_of(session), 80)
        )?;
    }
    Ok(())
}
