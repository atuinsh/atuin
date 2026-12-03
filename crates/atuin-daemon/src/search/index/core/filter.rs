use atuin_client::database::Scope;
use atuin_client::history::ShellSession;
use lasso::{Rodeo, Spur};
use uuid::Uuid;

use crate::search::index::core::{CommandData, SearchIndex, SessionPreload};

/// A [`Scope`] for one index, with most of its strings interned and parsed.
pub(super) enum CompiledFilter {
    All,
    Directory(Spur),
    /// The directory key prefix of the workspace.
    Workspace(String),
    Host(Spur),
    Session(Uuid),
    /// The session's own commands, plus those run before it started.
    SessionPreload(SessionPreload),
    /// Used when a target (host/dir/session) has never been seen by the index -- nothing can match.
    Nothing,
}

impl CompiledFilter {
    /// Compile `scope` for `index` by interning and parsing its strings.
    ///
    /// A [`Scope::SessionPreload`] needs a database query first if its session isn't cached.
    pub(super) fn compile(scope: &Scope, index: &SearchIndex) -> Result<Self, ShellSession> {
        let interner = &index.interner;
        Ok(match scope {
            Scope::Global => Self::All,
            Scope::Directory(dir) => {
                interner.get(CommandData::directory_key(dir)).map_or(Self::Nothing, Self::Directory)
            }
            Scope::Workspace(root) => Self::Workspace(CommandData::directory_key(root)),
            // TODO(markovejnovic): The database matches any user on this host, case-insensitively.
            // The index keys whole origins, so this only matches this host and user.
            Scope::Host(origin) => interner.get(origin.as_str()).map_or(Self::Nothing, Self::Host),
            Scope::Session(session) => {
                Uuid::parse_str(session).map_or(Self::Nothing, Self::Session)
            }
            Scope::SessionPreload(session) => match ShellSession::parse(session) {
                Some(session) => match index.cached_session_preload(&session) {
                    Some(preload) => Self::SessionPreload(preload),
                    None => return Err(session),
                },
                // A session without a start time can only find its own commands.
                None => Uuid::parse_str(session).map_or(Self::Nothing, Self::Session),
            },
        })
    }

    /// Check whether `data`, the command at `index`, matches this filter.
    pub fn matches(&self, index: u32, data: &CommandData, interner: &Rodeo) -> bool {
        match self {
            Self::All => true,
            Self::Nothing => false,
            Self::Directory(dir) => data.has_invocation_in_dir(*dir),
            Self::Workspace(prefix) => data.has_invocation_in_workspace(prefix, interner),
            Self::Host(hostname) => data.has_invocation_on_host(*hostname),
            Self::Session(session) => data.has_invocation_in_session(session),
            Self::SessionPreload(preload) => {
                preload.ran_before_session(index)
                    || data.has_invocation_in_session(&preload.session.id)
            }
        }
    }
}
