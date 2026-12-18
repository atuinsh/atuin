//! The facade that opens `store.db` and hands out the views over it.

use atuin_domain::record::{HostId, RecordTag};
use eyre::Result;

#[cfg(feature = "ai")]
use crate::ai_session::{AiSessionDatabase, AiSessionStore, DbError};
use crate::database::Sqlite;
use crate::dotfiles::{AliasStore, VarStore};
use crate::history::store::HistoryStore;
use crate::kv::KvStore;
use crate::legacy_migration::{KeySource, LegacyMigration, LegacyMigrationStats};
use crate::record::sqlite_store::SqliteStore;
use crate::scripts::ScriptStore;
use crate::settings::Settings;

/// A view refused to open because its records aren't migrated from an earlier Atuin version yet.
#[derive(Debug, thiserror::Error)]
#[error("Atuin hasn't migrated the {tag} records of an earlier version yet")]
pub struct PendingLegacyData {
    /// The tag of the records that aren't migrated yet.
    pub tag: RecordTag,
}

/// `store.db` and the views over it.
#[derive(Debug, Clone)]
pub struct Stores {
    store: SqliteStore,
    host_id: HostId,
}

impl Stores {
    /// Opens `store.db` and migrates the data that earlier Atuin versions left, if any.
    ///
    /// A read-only store, or a migration that fails, logs a warning and leaves that data pending.
    /// The views of the tags that hold pending data then refuse to open with [`PendingLegacyData`].
    /// The migration only reads the key file.
    pub async fn open(settings: &Settings) -> Result<Self> {
        let stores = Self::open_unmigrated(settings).await?;
        if let Err(err) = stores.migrate(settings).await {
            tracing::warn!(
                ?err,
                "failed to migrate the data of an earlier Atuin version, so that data stays \
                 pending"
            );
        }
        Ok(stores)
    }

    /// Opens `store.db` and leaves legacy data as it is.
    ///
    /// If the storage refuses writes, `store.db` opens read-only. The host id comes from the meta
    /// store, which stores a new host id for a machine that has none.
    pub async fn open_unmigrated(settings: &Settings) -> Result<Self> {
        let store = SqliteStore::open(settings).await?;
        let host_id = settings.host_id().await?;
        Ok(Self { store, host_id })
    }

    /// Migrates pending legacy data under the key file. Returns what was migrated.
    ///
    /// A read-only store stays unchanged, and the migration logs a warning if legacy data is
    /// pending. Legacy encrypted records fail the migration if the key file is missing or invalid.
    pub async fn migrate(&self, settings: &Settings) -> Result<LegacyMigrationStats> {
        LegacyMigration::builder()
            .store(&self.store)
            .settings(settings)
            .key(KeySource::KeyFile)
            .build()
            .run()
            .await
    }

    /// Wraps a `store` that is already open, with `host_id` as the id of this machine.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub const fn from_parts(store: SqliteStore, host_id: HostId) -> Self {
        Self { store, host_id }
    }

    /// The record store under every view.
    #[must_use]
    pub const fn record_store(&self) -> &SqliteStore {
        &self.store
    }

    /// The id of this machine, which every local write records as its host.
    #[must_use]
    pub const fn host_id(&self) -> HostId {
        self.host_id
    }

    /// The store that writes history. New records name this machine as their host.
    #[must_use]
    pub fn history(&self) -> HistoryStore {
        HistoryStore::new(self.store.clone(), self.host_id)
    }

    /// The reader of live history.
    #[must_use]
    pub fn history_db(&self) -> Sqlite {
        Sqlite::from_store(&self.store)
    }

    /// The key-value store. Fails with [`PendingLegacyData`] if legacy KV records are pending.
    pub async fn kv(&self) -> Result<KvStore> {
        self.ensure_migrated(RecordTag::Kv).await?;
        Ok(KvStore::new(self.store.clone(), self.host_id))
    }

    /// The script store. Fails with [`PendingLegacyData`] if legacy scripts are pending.
    pub async fn scripts(&self) -> Result<ScriptStore> {
        self.ensure_migrated(RecordTag::Script).await?;
        Ok(ScriptStore::new(self.store.clone(), self.host_id))
    }

    /// The shell aliases. Fails with [`PendingLegacyData`] if legacy aliases are pending.
    pub async fn aliases(&self) -> Result<AliasStore> {
        self.ensure_migrated(RecordTag::ConfigShellAlias).await?;
        Ok(AliasStore::new(self.store.clone()))
    }

    /// The shell variables. Fails with [`PendingLegacyData`] if legacy variables are pending.
    pub async fn vars(&self) -> Result<VarStore> {
        self.ensure_migrated(RecordTag::DotfilesVar).await?;
        Ok(VarStore::new(self.store.clone()))
    }

    /// The thread tables, which hold every thread that is migrated.
    #[cfg(feature = "ai")]
    pub fn threads(&self) -> Result<AiSessionDatabase, DbError> {
        AiSessionDatabase::from_store(&self.store)
    }

    /// The store that writes thread records. New records name this machine as their host.
    #[cfg(feature = "ai")]
    pub fn thread_records(&self) -> Result<AiSessionStore, DbError> {
        Ok(AiSessionStore::builder()
            .store(self.store.clone())
            .db(self.threads()?)
            .host_id(self.host_id)
            .build())
    }

    /// Opens the threads of `store.db` read-only, or returns `None` if `store.db` doesn't exist
    /// yet.
    ///
    /// Fails if the threads schema in `store.db` doesn't match this build. See
    /// [`DbError::is_unmigrated_schema`].
    #[cfg(feature = "ai")]
    pub async fn threads_read_only(
        settings: &Settings,
    ) -> Result<Option<AiSessionDatabase>, DbError> {
        let store_path = settings.store_path();
        if !store_path.exists() {
            return Ok(None);
        }
        AiSessionDatabase::open_read_only(store_path).await.map(Some)
    }

    /// Fails with [`PendingLegacyData`] if legacy records of `tag` aren't migrated yet.
    async fn ensure_migrated(&self, tag: RecordTag) -> Result<()> {
        if self.store.has_legacy_payload_in_tag(&tag).await? {
            return Err(PendingLegacyData { tag }.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::time::Duration;

    use atuin_common::encryption::paseto_v4;
    use atuin_common::env::MockEnv;
    #[cfg(unix)]
    use atuin_common::test_utils::ReadOnlyTree;
    use atuin_common::test_utils::capture::CapturedLogs;
    use atuin_common::test_utils::capture_logs;
    use atuin_common::utils::uuid_v7;
    use atuin_domain::record::{DecryptedData, Host, HostId, Record, RecordTag, RecordVersion};
    use rstest::{fixture, rstest};
    use tempfile::TempDir;

    use super::{PendingLegacyData, Stores};
    #[cfg(unix)]
    use crate::history::store::HistoryStore;
    use crate::legacy_migration::test_support::push_legacy_small_tag_records;
    #[cfg(unix)]
    use crate::legacy_migration::test_support::{push_legacy_history_record, sample_history};
    #[cfg(unix)]
    use crate::meta::MetaStore;
    use crate::record::sqlite_store::SqliteStore;
    use crate::settings::Settings;

    /// A view that refuses to open if its tag holds pending legacy data.
    #[derive(Clone, Copy, Debug)]
    enum View {
        Kv,
        Scripts,
        Aliases,
        Vars,
    }

    impl View {
        const ALL: [Self; 4] = [Self::Kv, Self::Scripts, Self::Aliases, Self::Vars];

        const fn tag(self) -> RecordTag {
            match self {
                Self::Kv => RecordTag::Kv,
                Self::Scripts => RecordTag::Script,
                Self::Aliases => RecordTag::ConfigShellAlias,
                Self::Vars => RecordTag::DotfilesVar,
            }
        }

        /// Opens this view of `stores` and drops it.
        async fn open(self, stores: &Stores) -> eyre::Result<()> {
            match self {
                Self::Kv => drop(stores.kv().await?),
                Self::Scripts => drop(stores.scripts().await?),
                Self::Aliases => drop(stores.aliases().await?),
                Self::Vars => drop(stores.vars().await?),
            }
            Ok(())
        }
    }

    struct Env {
        _home: TempDir,
        settings: Settings,
        /// `store.db`, opened without the facade, so that a test can add legacy records to it.
        store: SqliteStore,
        /// The host of the legacy records that a test adds.
        host_id: HostId,
    }

    #[fixture]
    fn home() -> TempDir {
        tempfile::tempdir().unwrap()
    }

    /// Settings that keep every file in `home`.
    fn settings_in(home: &TempDir) -> Settings {
        let env = MockEnv::install();
        env.set("ATUIN_HOME", home.path());
        Settings::builder()
            .expect("could not build settings builder")
            .build()
            .expect("could not build settings")
            .try_deserialize::<Settings>()
            .expect("could not deserialize settings")
    }

    #[fixture]
    async fn env(home: TempDir) -> Env {
        let settings = settings_in(&home);
        let store = SqliteStore::open(&settings).await.unwrap();
        Env {
            _home: home,
            settings,
            store,
            host_id: HostId(uuid_v7()),
        }
    }

    /// Stores a legacy encrypted record with `tag`, which a migration hasn't decoded yet.
    async fn push_pending_record(store: &SqliteStore, tag: RecordTag) {
        let record = Record::builder()
            .host(Host::new(HostId(uuid_v7())))
            .version(RecordVersion::V0)
            .tag(tag)
            .idx(0)
            .data(DecryptedData::from(b"pending-payload".to_vec()))
            .build()
            .encrypt(&paseto_v4::Key::generate());
        store.push_legacy_record(&record).await.unwrap();
    }

    /// Asserts that `view` failed with [`PendingLegacyData`] for `tag`.
    #[track_caller]
    fn assert_pending<T: std::fmt::Debug>(view: eyre::Result<T>, tag: &RecordTag) {
        let err = view.expect_err("a view of pending legacy data opened");
        assert_eq!(err.downcast_ref::<PendingLegacyData>().map(|pending| &pending.tag), Some(tag));
    }

    /// Asserts that `logs` holds a warning that contains `text`.
    #[track_caller]
    fn assert_warned(logs: &CapturedLogs, text: &str) {
        let warned = logs
            .get()
            .iter()
            .any(|log| log.level == tracing::Level::WARN && log.message.contains(text));
        assert!(warned, "expected a warning that contains {text:?}");
    }

    #[rstest]
    #[tokio::test]
    async fn open_migrates_legacy_data(#[future(awt)] env: Env) {
        let key = paseto_v4::Key::try_load_or_generate(&env.settings.key_path).unwrap();
        push_legacy_small_tag_records(&env.store, env.host_id, &key).await;

        let stores = Stores::open(&env.settings).await.unwrap();

        let kv = stores.kv().await.unwrap();
        assert_eq!(kv.get("app", "theme").await.unwrap().as_deref(), Some("dark"));
    }

    #[rstest]
    #[tokio::test]
    async fn open_unmigrated_leaves_legacy_data(#[future(awt)] env: Env) {
        let key = paseto_v4::Key::try_load_or_generate(&env.settings.key_path).unwrap();
        push_legacy_small_tag_records(&env.store, env.host_id, &key).await;

        let stores = Stores::open_unmigrated(&env.settings).await.unwrap();

        assert!(stores.record_store().has_any_legacy_payloads().await.unwrap());
    }

    #[rstest]
    #[tokio::test]
    async fn migrate_returns_what_it_migrated(#[future(awt)] env: Env) {
        let key = paseto_v4::Key::try_load_or_generate(&env.settings.key_path).unwrap();
        push_legacy_small_tag_records(&env.store, env.host_id, &key).await;
        let stores = Stores::open_unmigrated(&env.settings).await.unwrap();

        let stats = stores.migrate(&env.settings).await.unwrap();

        assert_eq!(stats.small_tags.migrated, 2);
        assert!(!stores.record_store().has_any_legacy_payloads().await.unwrap());
    }

    #[rstest]
    #[case::kv(View::Kv)]
    #[case::scripts(View::Scripts)]
    #[case::aliases(View::Aliases)]
    #[case::vars(View::Vars)]
    #[tokio::test]
    async fn views_refuse_if_their_tags_are_pending(#[future(awt)] env: Env, #[case] view: View) {
        let stores = Stores::open_unmigrated(&env.settings).await.unwrap();
        push_pending_record(&env.store, RecordTag::History).await;
        for other in View::ALL.into_iter().map(View::tag).filter(|tag| *tag != view.tag()) {
            push_pending_record(&env.store, other).await;
        }
        view.open(&stores).await.unwrap();

        push_pending_record(&env.store, view.tag()).await;

        assert_pending(view.open(&stores).await, &view.tag());
    }

    /// A read-only data directory still opens. The history that an earlier run migrated is
    /// readable, and the views of pending tags refuse to open.
    #[cfg(unix)]
    #[rstest]
    #[tokio::test]
    async fn a_read_only_store_opens_with_legacy_data_pending(#[future(awt)] env: Env) {
        let key = paseto_v4::Key::try_load_or_generate(&env.settings.key_path).unwrap();
        let entry = sample_history("echo migrated-before-the-lock");
        push_legacy_history_record(&env.store, env.host_id, &key, &entry).await;
        HistoryStore::new(env.store.clone(), env.host_id)
            .migrate_legacy_history(Some(&key), None, None)
            .await
            .unwrap();
        push_pending_record(&env.store, RecordTag::Kv).await;
        // An earlier run stored this machine's host id. A separate handle writes `meta.db`, so that
        // the facade first opens `meta.db` after the lock.
        let meta = MetaStore::new(
            &env.settings.meta.db_path,
            &env.settings.data_dir,
            Duration::from_secs(5),
        );
        meta.await.unwrap().host_id().await.unwrap();
        let Some(_locked) = ReadOnlyTree::lock(&env.settings.data_dir) else {
            return;
        };
        let logs = capture_logs();

        let stores = Stores::open(&env.settings).await.unwrap();

        assert!(stores.record_store().is_read_only());
        assert_warned(&logs, "read-only");
        let migrated = stores.history_db().load(entry.id).await.unwrap();
        assert_eq!(
            migrated.map(|history| history.command).as_deref(),
            Some("echo migrated-before-the-lock")
        );
        assert_pending(stores.kv().await, &RecordTag::Kv);
    }

    #[rstest]
    #[tokio::test]
    async fn open_without_a_key_file_leaves_legacy_data_pending(#[future(awt)] env: Env) {
        push_pending_record(&env.store, RecordTag::Kv).await;
        let logs = capture_logs();

        let stores = Stores::open(&env.settings).await.unwrap();

        assert_warned(&logs, "stays pending");
        assert_pending(stores.kv().await, &RecordTag::Kv);
        assert!(!env.settings.key_path.exists(), "opening the store created a key file");
    }

    #[cfg(feature = "ai")]
    #[rstest]
    #[tokio::test]
    async fn threads_read_only_opens_store_db_once_it_exists(home: TempDir) {
        let settings = settings_in(&home);
        assert!(Stores::threads_read_only(&settings).await.unwrap().is_none());

        let _ = SqliteStore::open(&settings).await.unwrap();

        assert!(Stores::threads_read_only(&settings).await.unwrap().is_some());
    }
}
