//! What message search indexes of a message.
//!
//! The live append, the backfill that rebuilds `messages_fts`, and the search that checks stored
//! messages against a query each build a message's text here, from the [`SearchIndex`] the
//! sidecar stores, so the three agree on what a message holds.

use atuin_common::harnesstools::access::Access;
use atuin_common::harnesstools::session::{Content, Role};
use rusqlite::Connection;

use super::query::query_scalar;
use super::{AiSessionDatabase, DbError};
use crate::ai_session::ContentBlocks;
use crate::settings::IndexedContent;

/// The kinds of content message search indexes: a set of [`IndexedContent`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchIndex(
    /// A bit for each kind. A sidecar keeps the set its index holds in
    /// `projection_state.search_index`, so a kind's bit must never change.
    i64,
);

impl SearchIndex {
    const fn bit(kind: IndexedContent) -> i64 {
        match kind {
            IndexedContent::Prompts => 1,
            IndexedContent::Replies => 1 << 1,
            IndexedContent::Reasoning => 1 << 2,
            IndexedContent::ToolCalls => 1 << 3,
            IndexedContent::Subagents => 1 << 4,
            IndexedContent::ToolOutput => 1 << 5,
            IndexedContent::Files => 1 << 6,
            IndexedContent::Commands => 1 << 7,
        }
    }

    /// Whether it indexes `kind`.
    #[must_use]
    pub const fn has(self, kind: IndexedContent) -> bool {
        self.0 & Self::bit(kind) != 0
    }

    /// The set as a sidecar stores it.
    pub(super) const fn bits(self) -> i64 {
        self.0
    }

    /// The set a sidecar stored as `bits`.
    pub(super) const fn from_bits(bits: i64) -> Self {
        Self(bits)
    }

    /// The [`ContentBlocks`] that can hold text it indexes: a message with none of them has
    /// nothing to index.
    pub(super) const fn blocks(self) -> i64 {
        let mut blocks = 0;
        if self.has(IndexedContent::Prompts) || self.has(IndexedContent::Replies) {
            blocks |= ContentBlocks::TEXT | ContentBlocks::OTHER;
        }
        if self.has(IndexedContent::Replies) {
            blocks |= ContentBlocks::SUMMARY | ContentBlocks::ERROR;
        }
        if self.has(IndexedContent::Reasoning) {
            blocks |= ContentBlocks::REASONING;
        }
        if self.has(IndexedContent::ToolCalls) || self.has(IndexedContent::Files) {
            blocks |= ContentBlocks::TOOL_USE | ContentBlocks::PATCH;
        }
        if self.has(IndexedContent::Commands) {
            blocks |= ContentBlocks::TOOL_USE;
        }
        if self.has(IndexedContent::ToolOutput) {
            blocks |= ContentBlocks::TOOL_RESULT;
        }
        blocks
    }

    /// The text it indexes of `content`, in a message `role` sent: empty when it indexes none.
    pub(super) fn body(self, role: &Role, content: &[Content]) -> String {
        let said = match role {
            Role::User => IndexedContent::Prompts,
            Role::Assistant | Role::System | Role::Tool | Role::Other(_) => IndexedContent::Replies,
        };
        let mut out = String::new();
        for block in content {
            self.push(&mut out, said, block);
        }
        out
    }

    fn push(self, out: &mut String, said: IndexedContent, block: &Content) {
        match block {
            Content::Text(text) if self.has(said) => Self::push_line(out, text),
            Content::Other(value) if self.has(said) => Self::push_json(out, value),
            Content::Summary(text) | Content::Error(text)
                if self.has(IndexedContent::Replies) =>
            {
                Self::push_line(out, text);
            }
            Content::Reasoning(text) if self.has(IndexedContent::Reasoning) => {
                Self::push_line(out, text);
            }
            Content::ToolUse(tool) => {
                if self.has(IndexedContent::ToolCalls) {
                    Self::push_line(out, &tool.name);
                    Self::push_json(out, &tool.input);
                }
                // A command can differ from its call's input, which may hold it escaped in a
                // script, so it is indexed as run even beside the input.
                if !self.has(IndexedContent::Files) && !self.has(IndexedContent::Commands) {
                    return;
                }
                let (accesses, _) = Access::all(&tool.name, &tool.input);
                for access in accesses {
                    if self.has(IndexedContent::Commands)
                        && let Some(command) = &access.command
                    {
                        Self::push_line(out, command);
                    }
                    if self.has(IndexedContent::Files) {
                        for path in access.reads.iter().chain(&access.writes) {
                            Self::push_line(out, path);
                        }
                    }
                }
            }
            // The files a call changed are what a search for them looks for. Their lines are
            // tool output like any other.
            Content::Patch(patch)
                if self.has(IndexedContent::ToolCalls) || self.has(IndexedContent::Files) =>
            {
                for file in &patch.files {
                    for path in std::iter::once(&file.path).chain(&file.moved_to) {
                        Self::push_line(out, path);
                    }
                }
            }
            Content::ToolResult(result) if self.has(IndexedContent::ToolOutput) => {
                Self::push_values(out, &result.output);
            }
            Content::Text(_)
            | Content::Other(_)
            | Content::Summary(_)
            | Content::Error(_)
            | Content::Reasoning(_)
            | Content::Patch(_)
            | Content::ToolResult(_)
            // Activity metadata, with no text to search.
            | Content::ReasoningSummary { .. }
            // This build can't tell text in the block from anything else, so the block isn't
            // indexed. A build that knows its kind indexes it after a migration projects the
            // message again.
            | Content::Unknown(_) => {}
        }
    }

    fn push_line(out: &mut String, text: &str) {
        out.push_str(text);
        out.push('\n');
    }

    fn push_json(out: &mut String, value: &serde_json::Value) {
        use std::fmt::Write as _;

        match value {
            serde_json::Value::String(text) => Self::push_line(out, text),
            serde_json::Value::Number(number) => {
                let _ = writeln!(out, "{number}");
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    Self::push_json(out, item);
                }
            }
            serde_json::Value::Object(entries) => {
                for (key, value) in entries {
                    Self::push_line(out, key);
                    Self::push_json(out, value);
                }
            }
            serde_json::Value::Bool(_) | serde_json::Value::Null => {}
        }
    }

    /// Every string and number in `value`, which is where structured tool output keeps its
    /// text: its keys name fields that every call's output has.
    fn push_values(out: &mut String, value: &serde_json::Value) {
        use std::fmt::Write as _;

        match value {
            serde_json::Value::String(text) => Self::push_line(out, text),
            serde_json::Value::Number(number) => {
                let _ = writeln!(out, "{number}");
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    Self::push_values(out, item);
                }
            }
            serde_json::Value::Object(entries) => {
                for value in entries.values() {
                    Self::push_values(out, value);
                }
            }
            serde_json::Value::Bool(_) | serde_json::Value::Null => {}
        }
    }
}

impl FromIterator<IndexedContent> for SearchIndex {
    fn from_iter<I: IntoIterator<Item = IndexedContent>>(kinds: I) -> Self {
        Self(kinds.into_iter().fold(0, |bits, kind| bits | Self::bit(kind)))
    }
}

/// What a sidecar's index holds of its stored messages: the [`SearchIndex`] it was built with,
/// read with the interned id of the user's role, which stored rows refer to.
#[derive(Clone, Copy, Debug)]
pub(super) struct IndexedText {
    pub(super) index: SearchIndex,
    user_role: Option<i64>,
}

impl IndexedText {
    /// Marks the index rebuilt to hold what [`Self::next`] read, which [`Self::of`] then reads.
    pub(super) const REBUILT: &str = "UPDATE projection_state SET search_index_ready = 1, \
                                      search_index = COALESCE(search_index_next, search_index), \
                                      search_index_next = NULL WHERE id = 0";

    /// What `conn`'s index holds, as of its current transaction.
    pub(super) fn of(conn: &Connection) -> Result<Self, DbError> {
        Self::read(conn, "SELECT search_index FROM projection_state WHERE id = 0")
    }

    /// What `conn`'s index is to hold once it is rebuilt.
    pub(super) fn next(conn: &Connection) -> Result<Self, DbError> {
        Self::read(
            conn,
            "SELECT COALESCE(search_index_next, search_index) FROM projection_state WHERE id = 0",
        )
    }

    fn read(conn: &Connection, sql: &'static str) -> Result<Self, DbError> {
        let index = query_scalar(sql).fetch_one(conn)?;
        let user_role = query_scalar("SELECT id FROM interned WHERE value = ?")
            .bind(serde_json::to_string(&Role::User)?)
            .fetch_optional(conn)?;
        Ok(Self {
            index: SearchIndex::from_bits(index),
            user_role,
        })
    }

    /// The text the index holds of a stored message, from its `role` id and its content columns.
    pub(super) fn body(
        self,
        role: i64,
        content: String,
        content_z: Option<Vec<u8>>,
    ) -> Result<String, DbError> {
        let contents = AiSessionDatabase::read_content(content, content_z)?;
        // Only the user's role tells text apart, so any other role stands for the rest.
        let role = if self.user_role == Some(role) {
            Role::User
        } else {
            Role::Assistant
        };
        Ok(self.index.body(&role, &contents))
    }
}
