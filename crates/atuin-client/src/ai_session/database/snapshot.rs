//! Storage of the session values that every message carries, once for all the messages that carry
//! the same values.

use rusqlite::Connection;

use super::query::{Query, query, query_scalar};
use super::{AiSessionDatabase, DbError};
use crate::ai_session::Message;

/// Finds the `session_snapshots` row that holds exactly the bound values, bound in the order of
/// the fields of [`SessionSnapshot`].
pub(super) const FIND: &str = "SELECT id FROM session_snapshots WHERE atuin_id IS ? AND title IS \
                               ? AND parent_session_id IS ? AND parent_harness IS ? AND \
                               parent_kind IS ? AND title_source IS ?";

const INSERT: &str = "INSERT INTO session_snapshots (atuin_id, title, parent_session_id, \
                      parent_harness, parent_kind, title_source) VALUES (?, ?, ?, ?, ?, ?)";

/// The values of a message that describe the message's session, as `session_snapshots` stores
/// them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct SessionSnapshot<'a> {
    atuin_id: Option<&'a [u8]>,
    title: Option<&'a str>,
    parent_session_id: Option<&'a str>,
    parent_harness: Option<i64>,
    parent_kind: Option<i64>,
    title_source: Option<i64>,
}

impl<'a> SessionSnapshot<'a> {
    pub(super) fn of(msg: &'a Message) -> Self {
        Self {
            atuin_id: msg.atuin_id.as_ref().map(|id| id.as_bytes().as_slice()),
            title: msg.session_title.as_deref(),
            parent_session_id: msg.parent.as_ref().map(|parent| parent.session.as_ref()),
            parent_harness: msg.parent.as_ref().map(|parent| parent.harness as i64),
            parent_kind: msg.parent_kind.map(AiSessionDatabase::parent_kind_repr),
            title_source: msg.session_title_source.map(AiSessionDatabase::title_source_repr),
        }
    }

    /// Returns the id of the stored snapshot that holds these values, and stores the snapshot
    /// first if no stored snapshot holds them. Returns `None` if every value is absent.
    pub(super) fn id(&self, conn: &Connection) -> Result<Option<i64>, DbError> {
        if *self == Self::default() {
            return Ok(None);
        }
        let found = self.bind(query_scalar(FIND)).fetch_optional(conn)?;
        match found {
            Some(id) => Ok(Some(id)),
            None => Ok(Some(self.bind(query(INSERT)).execute(conn)?.last_insert_rowid())),
        }
    }

    fn bind<O, F>(&self, statement: Query<'a, O, F>) -> Query<'a, O, F> {
        statement
            .bind(self.atuin_id)
            .bind(self.title)
            .bind(self.parent_session_id)
            .bind(self.parent_harness)
            .bind(self.parent_kind)
            .bind(self.title_source)
    }
}
