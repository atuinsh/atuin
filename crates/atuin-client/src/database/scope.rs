//! Filter modes resolved against the context they filter by.

use atuin_domain::record::CmdOrigin;
use sql_builder::{SqlBuilder, quote};

use super::{Context, origin_sql_filter, workspace_sql_filter};
use crate::history::ShellSession;
use crate::settings::FilterMode;

/// A [`FilterMode`] bound to the part of a [`Context`] that it filters by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// Every command.
    Global,
    /// Commands run on this origin's host, by any user.
    Host(CmdOrigin),
    /// Commands run in this session.
    Session(String),
    /// Commands run in this session, and every command run before the session started when its
    /// id records a start.
    SessionPreload(String),
    /// Commands run in this directory.
    Directory(String),
    /// Commands run in this directory or below it.
    Workspace(String),
}

impl Scope {
    /// Bind `mode` to the part of `context` that it filters by.
    ///
    /// A workspace is the repository root, or the cwd outside a repository.
    #[must_use]
    pub fn resolve(mode: FilterMode, context: &Context) -> Self {
        match mode {
            FilterMode::Global => Self::Global,
            FilterMode::Host => Self::Host(context.cmd_origin.clone()),
            FilterMode::Session => Self::Session(context.session.clone()),
            FilterMode::SessionPreload => Self::SessionPreload(context.session.clone()),
            FilterMode::Directory => Self::Directory(context.cwd.clone()),
            FilterMode::Workspace => Self::Workspace(context.workspace_root()),
        }
    }

    /// Restrict `sql` to the commands in this scope.
    ///
    /// Returns the values to bind to the `?1` and `?2` placeholders of a workspace, if any.
    pub(super) fn restrict(&self, sql: &mut SqlBuilder) -> Option<[String; 2]> {
        match self {
            Self::Global => {}
            Self::Host(origin) => {
                sql.and_where(origin_sql_filter(origin));
            }
            Self::Session(session) => {
                sql.and_where_eq("session", quote(session));
            }
            Self::SessionPreload(session) => {
                sql.and_where_eq("session", quote(session));
                if let Some(session) = ShellSession::parse(session) {
                    sql.or_where_lt("timestamp", session.start_unix_nanos());
                }
            }
            Self::Directory(cwd) => {
                sql.and_where_eq("cwd", quote(cwd));
            }
            Self::Workspace(root) => {
                let (filter, values) = workspace_sql_filter(root);
                sql.and_where(filter);
                return Some(values);
            }
        }
        None
    }
}
