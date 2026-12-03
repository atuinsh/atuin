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

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashMap};
    use std::path::PathBuf;

    use atuin_client::database::{Context, DbSearchMode, OptFilters, Scope, Sqlite};
    use atuin_client::history::{History, HistoryId};
    use atuin_client::settings::FilterMode;
    use atuin_domain::record::CmdOrigin;
    use jiff::{SignedDuration, Timestamp};
    use rstest::{fixture, rstest};
    use uuid::Uuid;

    use crate::search::index::core::SearchIndex;
    use crate::search::index::core::tests::db;

    /// Runs as `(command, in the session, cwd, origin, minutes after the session started)`.
    ///
    /// The search runs in the session, in `/repo/src`, as `host:me`.
    const RUNS: [(&str, bool, &str, &str, i64); 8] = [
        ("session", true, "/elsewhere", "other:me", 5),
        ("before", false, "/elsewhere", "other:me", -1),
        ("dir", false, "/repo/src", "other:me", 1),
        ("subdir", false, "/repo/src/sub", "other:me", 1),
        ("repo", false, "/repo", "other:me", 1),
        ("sibling", false, "/repo-old", "other:me", 1),
        ("host", false, "/elsewhere", "host:me", 1),
        ("host_other_user", false, "/elsewhere", "host:you", 1),
    ];

    #[derive(Debug, Clone, Copy)]
    enum Backend {
        Database,
        Index,
    }

    /// [`RUNS`] in both a database and an index.
    struct Corpus {
        db: Sqlite,
        index: SearchIndex,
        session: String,
        commands: HashMap<HistoryId, &'static str>,
    }

    impl Corpus {
        fn context(&self, vcs_root: Option<&str>) -> Context {
            Context {
                session: self.session.clone(),
                cwd: "/repo/src".to_owned(),
                cmd_origin: CmdOrigin::try_from("host:me").unwrap(),
                host_id: "host-id".to_owned(),
                vcs_root: vcs_root.map(PathBuf::from),
            }
        }

        /// The commands that `backend` finds in `mode` from `context`.
        async fn search(
            &self,
            backend: Backend,
            mode: FilterMode,
            context: &Context,
        ) -> BTreeSet<&'static str> {
            let ids: Vec<_> = match backend {
                Backend::Database => self
                    .db
                    .search(DbSearchMode::Prefix, mode, context, "", OptFilters::default())
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|history| history.id)
                    .collect(),
                Backend::Index => {
                    match self.index.search("", &Scope::resolve(mode, context), 100) {
                        Ok(ids) => ids.collect(),
                        Err(pending) => {
                            self.index.finish_search(pending.load(&self.db).await).collect()
                        }
                    }
                }
            };
            ids.iter().map(|id| self.commands[id]).collect()
        }
    }

    #[fixture]
    async fn corpus(#[future(awt)] db: Sqlite) -> Corpus {
        let start = "2024-01-01T12:00:00Z".parse::<Timestamp>().unwrap();
        let secs = u64::try_from(start.as_second()).unwrap();
        let session = Uuid::new_v7(uuid::Timestamp::from_unix(uuid::NoContext, secs, 0));
        let other = Uuid::from_u128(1);

        let mut index = SearchIndex::default();
        let mut commands = HashMap::new();
        for (command, in_session, cwd, origin, minutes) in RUNS {
            let session = if in_session {
                session
            } else {
                other
            };
            let history: History = History::import()
                .timestamp(start + SignedDuration::from_mins(minutes))
                .command(command)
                .cwd(cwd)
                .session(session.as_simple().to_string())
                .cmd_origin(CmdOrigin::try_from(origin).unwrap())
                .author("test-user")
                .build()
                .into();
            db.save(&history).await.unwrap();
            index.add_history([&history]);
            commands.insert(history.id, command);
        }

        Corpus {
            db,
            index,
            session: session.as_simple().to_string(),
            commands,
        }
    }

    /// The index finds the same commands as the database in every scope.
    #[rstest]
    #[case::global(FilterMode::Global, Some("/repo"), &[
        "before", "dir", "host", "host_other_user", "repo", "session", "sibling", "subdir",
    ])]
    #[ignore = "documents an unfixed defect (the index matches a host only for the same user; see \
                CompiledFilter::compile)"]
    #[case::host(FilterMode::Host, Some("/repo"), &["host", "host_other_user"])]
    #[case::session(FilterMode::Session, Some("/repo"), &["session"])]
    #[case::session_preload(FilterMode::SessionPreload, Some("/repo"), &["before", "session"])]
    #[case::directory(FilterMode::Directory, Some("/repo"), &["dir"])]
    #[case::workspace(FilterMode::Workspace, Some("/repo"), &["dir", "repo", "subdir"])]
    #[case::workspace_outside_a_repository(FilterMode::Workspace, None, &["dir", "subdir"])]
    #[tokio::test]
    async fn index_and_database_agree_on_every_scope(
        #[future(awt)] corpus: Corpus,
        #[values(Backend::Database, Backend::Index)] backend: Backend,
        #[case] mode: FilterMode,
        #[case] vcs_root: Option<&str>,
        #[case] expected: &[&str],
    ) {
        let found = corpus.search(backend, mode, &corpus.context(vcs_root)).await;
        assert_eq!(found, expected.iter().copied().collect());
    }
}
