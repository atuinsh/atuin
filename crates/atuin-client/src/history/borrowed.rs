use atuin_domain::record::{CmdOrigin, UNKNOWN_USER};
use jiff::Timestamp;

use super::{AuthorKind, History, HistoryId, is_known_agent};

/// A [`History`] entry that borrows its text, for example from a database row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryRef<'a> {
    pub id: HistoryId,
    pub timestamp: Timestamp,
    pub duration: i64,
    pub exit: i64,
    pub command: &'a str,
    pub cwd: &'a str,
    pub session: &'a str,
    pub cmd_origin: &'a CmdOrigin,
    pub author: &'a str,
    pub intent: Option<&'a str>,
    pub deleted_at: Option<Timestamp>,
    pub shell: Option<&'a str>,
    pub author_kind: Option<AuthorKind>,
}

impl HistoryRef<'_> {
    /// See [`History::is_agent`].
    #[must_use]
    pub fn is_agent(&self) -> bool {
        match self.author_kind {
            Some(kind) => kind == AuthorKind::Agent,
            None => {
                // The username the author would have defaulted to. `CmdOrigin::parse_lenient`
                // maps a legacy colonless hostname to a placeholder user ("unknown-user"), but
                // old writers defaulted the author to the whole hostname there — as does the SQL
                // author filter's user expression — so compare against the host in that case.
                let user = self.cmd_origin.user();
                let defaulted = if user.as_ref() == UNKNOWN_USER {
                    self.cmd_origin.host().into_inner()
                } else {
                    user.into_inner()
                };
                is_known_agent(self.author) && self.author != defaulted
            }
        }
    }
}

impl<'a> From<&'a History> for HistoryRef<'a> {
    fn from(history: &'a History) -> Self {
        let History {
            id,
            timestamp,
            duration,
            exit,
            command,
            cwd,
            session,
            cmd_origin,
            author,
            intent,
            deleted_at,
            shell,
            author_kind,
        } = history;
        Self {
            id: *id,
            timestamp: *timestamp,
            duration: *duration,
            exit: *exit,
            command,
            cwd,
            session,
            cmd_origin,
            author,
            intent: intent.as_deref(),
            deleted_at: *deleted_at,
            shell: shell.as_deref(),
            author_kind: *author_kind,
        }
    }
}
