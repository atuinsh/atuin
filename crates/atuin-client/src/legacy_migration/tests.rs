use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use atuin_common::db::sqlite::remove_database_files;
use atuin_common::encryption::paseto_v4;
use atuin_common::env::MockEnv;
use atuin_common::path::{AbsPathBuf, PathBufExt as _};
#[cfg(unix)]
use atuin_common::test_utils::ReadOnlyTree;
#[cfg(unix)]
use atuin_common::test_utils::capture_logs;
use atuin_common::utils::uuid_v7;
use atuin_domain::record::{EncryptedData, Host, HostId, Record, RecordTag, RecordVersion};
use rstest::{fixture, rstest};
use tempfile::TempDir;

use super::test_support::{
    LegacyMigrationWriteBlock, StoreWriteLock, create_legacy_db_files, in_legacy,
    push_legacy_history_record, push_legacy_small_tag_records, push_legacy_unsupported_record,
    sample_history, write_legacy_history_db,
};
#[cfg(feature = "ai")]
use super::test_support::{LegacyThreadsDbLock, push_legacy_thread_record, sample_thread_message};
use super::{
    HistoryMigrationOutcome, KeySource, LegacyMigration, LegacyMigrationSnapshot,
    LegacyMigrationStats, LegacyMigrationTask, MigrationOutcome,
};
use crate::database::Sqlite;
use crate::history::History;
use crate::history::store::{HistoryMigrationStats, HistoryStore, LegacyHistoryState};
use crate::kv::KvStore;
use crate::record::sqlite_store::{LegacyDatabase, SmallTagsMigrationStats, SqliteStore};
use crate::scripts::ScriptStore;
use crate::settings::{DbLocation, Settings};

struct Env {
    tmp: TempDir,
    settings: Settings,
    store: SqliteStore,
    host_id: HostId,
}

/// A copy of a test's `store.db`, open read-only in a folder without write permission.
#[cfg(unix)]
struct ReadOnlyCopy {
    store: SqliteStore,
    _locked: ReadOnlyTree,
}

impl Env {
    async fn migrate(&self, key: KeySource<'_>) -> eyre::Result<LegacyMigrationStats> {
        self.migrate_store(&self.store, key).await
    }

    async fn migrate_store(
        &self,
        store: &SqliteStore,
        key: KeySource<'_>,
    ) -> eyre::Result<LegacyMigrationStats> {
        LegacyMigration::builder()
            .store(store)
            .settings(&self.settings)
            .key(key)
            .build()
            .run()
            .await
    }

    /// Copies `store.db` into a folder without write permission and opens the copy.
    ///
    /// Returns `None` if this process can write to the folder anyway, as root can.
    #[cfg(unix)]
    async fn read_only_copy(&self) -> Option<ReadOnlyCopy> {
        let conn = rusqlite::Connection::open(self.store_db_path()).unwrap();
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).unwrap();
        drop(conn);

        let ro_dir = self.tmp.path().join("ro-data");
        std::fs::create_dir(&ro_dir).unwrap();
        let ro_store_path = ro_dir.join("store.db");
        std::fs::copy(self.store_db_path(), &ro_store_path).unwrap();
        let locked = ReadOnlyTree::lock(&ro_dir)?;
        let store = SqliteStore::new(&ro_store_path, Duration::from_secs(5)).await.unwrap();
        assert!(store.is_read_only());

        Some(ReadOnlyCopy {
            store,
            _locked: locked,
        })
    }

    fn kv_db_path(&self) -> &Path {
        self.settings.kv.db_path.file().unwrap()
    }

    fn scripts_db_path(&self) -> &Path {
        self.settings.scripts.db_path.file().unwrap()
    }

    fn history_db_path(&self) -> &Path {
        self.settings.db_path.file().unwrap()
    }

    fn meta_db_path(&self) -> &Path {
        self.settings.meta.db_path.file().unwrap()
    }

    fn store_db_path(&self) -> PathBuf {
        self.settings.store_path()
    }

    fn records_db_path(&self) -> &Path {
        self.settings.record_store_path.file().unwrap()
    }

    async fn imported(&self, database: LegacyDatabase) -> bool {
        self.store.legacy_database_imported(database).await.unwrap()
    }

    async fn kv_theme(&self) -> Option<String> {
        KvStore::new(self.store.clone(), self.host_id).get("app", "theme").await.unwrap()
    }

    async fn deploy_script(&self) -> Option<String> {
        let scripts = ScriptStore::new(self.store.clone(), self.host_id);
        scripts.get_by_name("deploy").await.unwrap().map(|script| script.script)
    }

    async fn history_command(&self, entry: &History) -> Option<String> {
        Sqlite::from_store(&self.store).load(entry.id).await.unwrap().map(|h| h.command)
    }

    async fn history_count(&self) -> i64 {
        Sqlite::from_store(&self.store).history_count(false).await.unwrap()
    }

    /// Spawns a [`LegacyMigrationTask`] over this store, with the settings of this test.
    async fn spawn_task(&self, key: &paseto_v4::Key) -> LegacyMigrationTask {
        let settings = Arc::new(settings_in(self.tmp.path()));
        LegacyMigrationTask::spawn(self.store.clone(), settings, key.clone()).await.unwrap()
    }

    /// Stores a legacy record of each tag that this build migrates, under `key`. Returns how many
    /// records it stored.
    async fn push_legacy_records_of_every_tag(&self, key: &paseto_v4::Key) -> u64 {
        push_legacy_small_tag_records(&self.store, self.host_id, key).await;
        push_legacy_unsupported_record(&self.store, self.host_id, key, "future-widget").await;
        let entry = sample_history("echo legacy-history");
        push_legacy_history_record(&self.store, self.host_id, key, &entry).await;
        #[cfg(feature = "ai")]
        {
            let message = sample_thread_message("legacy-session", "legacy-line");
            push_legacy_thread_record(&self.store, self.host_id, key, message).await;
            5
        }
        #[cfg(not(feature = "ai"))]
        4
    }
}

/// Settings that keep every file in `home`.
fn settings_in(home: &Path) -> Settings {
    let env = MockEnv::install();
    env.set("ATUIN_HOME", home);
    Settings::builder()
        .expect("could not build settings builder")
        .build()
        .expect("could not build settings")
        .try_deserialize::<Settings>()
        .expect("could not deserialize settings")
}

#[fixture]
async fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let settings = settings_in(tmp.path());
    let store = SqliteStore::open(&settings).await.unwrap();

    Env {
        tmp,
        settings,
        store,
        host_id: HostId(uuid_v7()),
    }
}

/// Asserts that the file at `path` moved into the `legacy/` folder beside it.
#[track_caller]
fn assert_moved(path: &Path) {
    assert!(!path.exists(), "{} is still at its old path", path.display());
    assert!(in_legacy(path).exists(), "{} isn't in legacy/", path.display());
}

/// Asserts that the database at `path` moved into the `legacy/` folder beside it, along with its
/// `-wal` and `-shm` files.
#[track_caller]
fn assert_moved_with_companions(path: &Path) {
    let mut file = OsString::with_capacity(path.as_os_str().len() + 4);
    for suffix in ["", "-wal", "-shm"] {
        file.clear();
        file.push(path);
        file.push(suffix);
        assert_moved(Path::new(&file));
    }
}

/// Asserts that the file at `path` stayed in place, and that nothing moved into the `legacy/`
/// folder beside it.
#[track_caller]
fn assert_in_place(path: &Path) {
    assert!(path.exists(), "{} left its old path", path.display());
    let legacy = path.with_file_name("legacy");
    assert!(!legacy.exists(), "{} exists", legacy.display());
}

/// How a test hands the key to the migration.
#[derive(Clone, Copy, Debug)]
enum KeyKind {
    /// The key file holds the key.
    File,
    /// The caller passes the key, and the key file doesn't exist.
    Loaded,
}

#[rstest]
#[tokio::test]
async fn clean_store_loads_neither_key_nor_host_id_and_moves_small_tag_dbs_into_legacy(
    #[future(awt)] env: Env,
) {
    create_legacy_db_files(env.kv_db_path()).await;
    create_legacy_db_files(env.scripts_db_path()).await;

    let stats = env.migrate(KeySource::KeyFile).await.unwrap();

    assert_eq!(stats, LegacyMigrationStats::default());
    assert!(!env.settings.key_path.exists(), "the key file must not be created");
    assert!(!env.meta_db_path().exists(), "the host id must not be loaded");
    assert_moved_with_companions(env.kv_db_path());
    assert_moved_with_companions(env.scripts_db_path());
}

#[rstest]
#[tokio::test]
async fn legacy_data_of_every_tag_migrates_once(
    #[future(awt)] env: Env,
    #[values(KeyKind::File, KeyKind::Loaded)] key_kind: KeyKind,
) {
    let key = match key_kind {
        KeyKind::File => paseto_v4::Key::try_load_or_generate(&env.settings.key_path).unwrap(),
        KeyKind::Loaded => paseto_v4::Key::generate(),
    };
    let key_source = match key_kind {
        KeyKind::File => KeySource::KeyFile,
        KeyKind::Loaded => KeySource::Loaded(&key),
    };
    push_legacy_small_tag_records(&env.store, env.host_id, &key).await;
    push_legacy_unsupported_record(&env.store, env.host_id, &key, "future-widget").await;
    let encrypted_entry = sample_history("echo legacy-encrypted-record");
    push_legacy_history_record(&env.store, env.host_id, &key, &encrypted_entry).await;
    let legacy_db_entry = sample_history("echo legacy-db-row");
    write_legacy_history_db(env.history_db_path(), &legacy_db_entry);
    create_legacy_db_files(env.kv_db_path()).await;
    create_legacy_db_files(env.scripts_db_path()).await;

    let stats = env.migrate(key_source).await.unwrap();

    assert_eq!(stats.small_tags.migrated, 2);
    assert_eq!(stats.history.migrated_records, 1);
    assert_eq!(stats.history.imported_legacy_rows, 1);
    assert_eq!(stats.unsupported_tags, 1);
    assert!(!env.store.has_any_legacy_payloads().await.unwrap());
    assert_eq!(env.store.skipped_counts().await.unwrap().unknown_version, 1);
    assert_eq!(env.kv_theme().await.as_deref(), Some("dark"));
    assert_eq!(env.deploy_script().await.as_deref(), Some("echo deploy"));
    assert_eq!(
        env.history_command(&encrypted_entry).await.as_deref(),
        Some("echo legacy-encrypted-record")
    );
    assert_eq!(env.history_command(&legacy_db_entry).await.as_deref(), Some("echo legacy-db-row"));
    assert_moved_with_companions(env.kv_db_path());
    assert_moved_with_companions(env.scripts_db_path());
    assert_moved(env.history_db_path());
    assert!(env.imported(LegacyDatabase::History).await);
    if matches!(key_kind, KeyKind::Loaded) {
        assert!(!env.settings.key_path.exists(), "the key file must not be created");
    }

    // The second run finds nothing to migrate, so the run doesn't need the key file. An earlier
    // version that runs after the import creates `history.db` again. The second run skips the
    // import of the new file. `legacy/` already holds the name `history.db`, so the new file moves
    // under a numbered name.
    let _ = std::fs::remove_file(&env.settings.key_path);
    write_legacy_history_db(env.history_db_path(), &sample_history("echo after-import"));
    assert_eq!(env.migrate(KeySource::KeyFile).await.unwrap(), LegacyMigrationStats::default());
    assert_eq!(env.kv_theme().await.as_deref(), Some("dark"));
    assert_eq!(env.history_count().await, 2);
    assert!(!env.history_db_path().exists());
    assert!(in_legacy(env.history_db_path()).with_file_name("history-2.db").exists());
}

/// Which legacy encrypted records a test stores.
#[derive(Clone, Copy, Debug)]
enum EncryptedTag {
    SmallTags,
    History,
}

#[rstest]
#[case::small_tags(EncryptedTag::SmallTags)]
#[case::history(EncryptedTag::History)]
#[tokio::test]
async fn encrypted_legacy_records_without_key_file_fail_and_keep_legacy_dbs(
    #[future(awt)] env: Env,
    #[case] tag: EncryptedTag,
) {
    let key = paseto_v4::Key::generate();
    match tag {
        EncryptedTag::SmallTags => {
            push_legacy_small_tag_records(&env.store, env.host_id, &key).await;
        }
        EncryptedTag::History => {
            let entry = sample_history("echo encrypted-without-key");
            push_legacy_history_record(&env.store, env.host_id, &key, &entry).await;
        }
    }
    write_legacy_history_db(env.history_db_path(), &sample_history("echo preserve-me"));
    create_legacy_db_files(env.kv_db_path()).await;

    assert!(env.migrate(KeySource::KeyFile).await.is_err());

    assert!(env.store.has_any_legacy_payloads().await.unwrap());
    assert!(env.history_db_path().exists());
    if matches!(tag, EncryptedTag::SmallTags) {
        assert!(env.kv_db_path().exists());
    }
}

/// Which legacy history data that needs no key a test stores.
#[derive(Clone, Copy, Debug)]
enum KeylessHistory {
    HistoryDb,
    PlaintextPackfile,
}

#[rstest]
#[case::history_db(KeylessHistory::HistoryDb)]
#[case::plaintext_packfile(KeylessHistory::PlaintextPackfile)]
#[tokio::test]
async fn keyless_legacy_history_migrates_without_key_file(
    #[future(awt)] env: Env,
    #[case] data: KeylessHistory,
) {
    let entry = sample_history("echo offline-legacy-db");
    match data {
        KeylessHistory::HistoryDb => write_legacy_history_db(env.history_db_path(), &entry),
        KeylessHistory::PlaintextPackfile => {
            let payload = serde_json::json!({
                "host": env.host_id,
                "tag": RecordTag::History,
                "start_idx": 0,
                "end_idx": 1,
            });
            let manifest = Record::builder()
                .host(Host::new(env.host_id))
                .idx(0)
                .tag(RecordTag::Packfile)
                .version(RecordVersion::V1)
                .data(EncryptedData {
                    raw: format!("001{payload}"),
                    cek: String::new(),
                })
                .build();
            env.store.push_legacy_record(&manifest).await.unwrap();
        }
    }

    env.migrate(KeySource::KeyFile).await.unwrap();

    assert!(!env.settings.key_path.exists(), "the key file must not be created");
    assert_eq!(HistoryStore::legacy_state(&env.store).await.unwrap(), LegacyHistoryState::Clean);
    if matches!(data, KeylessHistory::HistoryDb) {
        assert_moved(env.history_db_path());
        assert!(env.imported(LegacyDatabase::History).await);
        assert_eq!(env.history_command(&entry).await.as_deref(), Some("echo offline-legacy-db"));
    }
}

#[derive(Clone, Copy, Debug)]
enum SamePathKind {
    Raw,
    #[cfg(unix)]
    Symlink,
}

#[rstest]
#[case::raw_same_path(SamePathKind::Raw)]
#[cfg_attr(unix, case::symlink_same_path(SamePathKind::Symlink))]
#[tokio::test]
async fn records_db_isnt_imported_when_history_db_path_names_it(
    #[future(awt)] env: Env,
    #[case] kind: SamePathKind,
) {
    let mut env = env;
    let records_path = env.records_db_path().to_path_buf();
    create_legacy_db_files(&records_path).await;
    match kind {
        SamePathKind::Raw => env.settings.db_path = env.settings.record_store_path.clone(),
        #[cfg(unix)]
        SamePathKind::Symlink => {
            let link = env.history_db_path().to_path_buf();
            std::os::unix::fs::symlink(&records_path, &link).unwrap();
            env.settings.db_path = DbLocation::File(AbsPathBuf::new(link).unwrap());
        }
    }
    let key = paseto_v4::Key::generate();
    let entry = sample_history("echo shared-store-path");
    push_legacy_history_record(&env.store, env.host_id, &key, &entry).await;

    env.migrate(KeySource::Loaded(&key)).await.unwrap();

    assert!(!env.imported(LegacyDatabase::History).await, "records.db was read as history.db");
    assert_eq!(HistoryStore::legacy_state(&env.store).await.unwrap(), LegacyHistoryState::Clean);
    assert_eq!(env.history_command(&entry).await.as_deref(), Some("echo shared-store-path"));
    assert_moved_with_companions(&records_path);
    // A `db_path` symlink to `records.db` dangles once `records.db` moves. `paths_ok` must still
    // hold, so that `atuin init` prints the shell setup.
    assert!(env.settings.paths_ok());
}

/// Which database setting names `store.db` in a test.
#[derive(Clone, Copy, Debug)]
enum SettingThatNamesStoreDb {
    /// `db_path`, before `store.db` records the import of a legacy `history.db`.
    HistoryDb,
    /// `db_path`, after `store.db` recorded the import of a legacy `history.db` at another path.
    ImportedHistoryDb,
    RecordStore,
    Kv,
    Scripts,
    /// `record_store_path`, through a symlink to the folder of `store.db`.
    #[cfg(unix)]
    RecordStoreThroughLinkedFolder,
}

/// `store.db` stays in place if a database setting names `store.db`.
///
/// If `db_path` names `store.db`, the migration also skips the legacy history import.
#[rstest]
#[case::history_db(SettingThatNamesStoreDb::HistoryDb)]
#[case::imported_history_db(SettingThatNamesStoreDb::ImportedHistoryDb)]
#[case::record_store(SettingThatNamesStoreDb::RecordStore)]
#[case::kv(SettingThatNamesStoreDb::Kv)]
#[case::scripts(SettingThatNamesStoreDb::Scripts)]
#[cfg_attr(
    unix,
    case::record_store_through_linked_folder(
        SettingThatNamesStoreDb::RecordStoreThroughLinkedFolder
    )
)]
#[tokio::test]
async fn store_db_stays_when_a_database_setting_names_it(
    #[future(awt)] env: Env,
    #[case] setting: SettingThatNamesStoreDb,
) {
    let mut env = env;
    let store_db = DbLocation::File(AbsPathBuf::new(env.store_db_path()).unwrap());
    match setting {
        SettingThatNamesStoreDb::HistoryDb => env.settings.db_path = store_db,
        SettingThatNamesStoreDb::ImportedHistoryDb => {
            env.store.mark_legacy_database_imported(LegacyDatabase::History).await.unwrap();
            env.settings.db_path = store_db;
        }
        SettingThatNamesStoreDb::RecordStore => env.settings.record_store_path = store_db,
        SettingThatNamesStoreDb::Kv => env.settings.kv.db_path = store_db,
        SettingThatNamesStoreDb::Scripts => env.settings.scripts.db_path = store_db,
        #[cfg(unix)]
        SettingThatNamesStoreDb::RecordStoreThroughLinkedFolder => {
            let link = env.tmp.path().join("linked-data");
            std::os::unix::fs::symlink(&env.settings.data_dir, &link).unwrap();
            env.settings.record_store_path =
                DbLocation::File(AbsPathBuf::new(link.joined("store.db")).unwrap());
        }
    }

    assert_eq!(env.migrate(KeySource::KeyFile).await.unwrap(), LegacyMigrationStats::default());

    assert_in_place(&env.store_db_path());
    if matches!(setting, SettingThatNamesStoreDb::HistoryDb) {
        assert!(!env.imported(LegacyDatabase::History).await, "store.db was read as history.db");
    }
}

/// A read-only store skips the migration, with a warning, and keeps its legacy data pending.
#[cfg(unix)]
#[rstest]
#[tokio::test]
async fn a_read_only_store_skips_pending_legacy_records(#[future(awt)] env: Env) {
    let key = paseto_v4::Key::generate();
    let entry = sample_history("echo pending-on-ro");
    push_legacy_history_record(&env.store, env.host_id, &key, &entry).await;
    let Some(ro) = env.read_only_copy().await else {
        return;
    };
    let logs = capture_logs();

    let stats = env.migrate_store(&ro.store, KeySource::Loaded(&key)).await.unwrap();

    assert_eq!(stats, LegacyMigrationStats::default());
    assert!(ro.store.has_any_legacy_payloads().await.unwrap());
    assert!(
        logs.get()
            .iter()
            .any(|log| log.level == tracing::Level::WARN && log.message.contains("read-only")),
        "expected a warning about the read-only store"
    );
}

#[cfg(unix)]
#[rstest]
#[tokio::test]
async fn a_read_only_store_moves_nothing(#[future(awt)] env: Env) {
    env.store.mark_legacy_database_imported(LegacyDatabase::History).await.unwrap();
    create_legacy_db_files(env.history_db_path()).await;
    let Some(ro) = env.read_only_copy().await else {
        return;
    };

    env.migrate_store(&ro.store, KeySource::KeyFile).await.unwrap();

    assert_in_place(env.history_db_path());
}

/// The migration leaves `unknown_version` rows in place, because only sync, which downloads the
/// records again, retries them.
#[rstest]
#[tokio::test]
async fn migration_leaves_unknown_version_rows_alone(#[future(awt)] env: Env) {
    let key = paseto_v4::Key::generate();
    push_legacy_small_tag_records(&env.store, env.host_id, &key).await;
    let conn = rusqlite::Connection::open(env.store_db_path()).unwrap();
    conn.execute_batch(
        "update store set skipped = 'unknown_version';
         delete from legacy_store_payloads;",
    )
    .unwrap();
    drop(conn);

    let stats = env.migrate(KeySource::Loaded(&key)).await.unwrap();

    assert_eq!(stats.small_tags, SmallTagsMigrationStats::default());
    assert_eq!(env.kv_theme().await, None);
    assert_eq!(env.store.skipped_counts().await.unwrap().unknown_version, 2);
    assert!(env.store.retry_series().await.unwrap().is_empty());
}

#[rstest]
#[tokio::test]
async fn failed_migration_keeps_legacy_dbs_until_a_later_run_succeeds(#[future(awt)] env: Env) {
    let key = paseto_v4::Key::generate();
    push_legacy_small_tag_records(&env.store, env.host_id, &key).await;
    let entry = sample_history("echo legacy-history");
    push_legacy_history_record(&env.store, env.host_id, &key, &entry).await;
    write_legacy_history_db(env.history_db_path(), &sample_history("echo legacy-db-row"));
    create_legacy_db_files(env.kv_db_path()).await;

    {
        let _block = LegacyMigrationWriteBlock::install(&env.store_db_path());
        assert!(env.migrate(KeySource::Loaded(&key)).await.is_err());
        assert!(env.kv_db_path().exists());
        assert!(env.history_db_path().exists());
        assert!(env.store.has_legacy_encrypted_small_tags().await.unwrap());
    }

    env.migrate(KeySource::Loaded(&key)).await.unwrap();

    assert!(!env.store.has_any_legacy_payloads().await.unwrap());
    assert_moved_with_companions(env.kv_db_path());
    assert_moved(env.history_db_path());
    assert_eq!(env.history_count().await, 2);
}

/// A failed move leaves the database at its path, and the next run moves the database.
///
/// The run that fails to move the database still succeeds.
#[rstest]
#[tokio::test]
async fn a_failed_move_is_retried_by_the_next_run(#[future(awt)] env: Env) {
    create_legacy_db_files(env.kv_db_path()).await;
    // A file where the `legacy/` folder belongs makes the move fail.
    let blocker = env.kv_db_path().with_file_name("legacy");
    std::fs::write(&blocker, b"in the way").unwrap();

    env.migrate(KeySource::KeyFile).await.unwrap();
    assert!(env.kv_db_path().exists());

    std::fs::remove_file(&blocker).unwrap();
    env.migrate(KeySource::KeyFile).await.unwrap();

    assert_moved_with_companions(env.kv_db_path());
}

/// The threads databases move, and their search indexes go, once `store.db` marks the threads
/// imported.
#[cfg(feature = "ai")]
#[rstest]
#[case::imported(true)]
#[case::pending(false)]
#[tokio::test]
async fn thread_databases_move_once_marked_imported(
    #[future(awt)] env: Env,
    #[case] imported: bool,
) {
    if imported {
        env.store.mark_legacy_database_imported(LegacyDatabase::Threads).await.unwrap();
    }
    let thread_dbs = ["threads-smolqlite.db", "threads.db", "ai_session_sidecar.db"]
        .map(|name| env.settings.data_dir.join(name));
    let indexes = thread_dbs.clone().map(|path| path.with_added_extension("search"));
    for (path, index) in thread_dbs.iter().zip(&indexes) {
        create_legacy_db_files(path).await;
        let commit = index.join("1");
        std::fs::create_dir_all(&commit).unwrap();
        std::fs::write(commit.joined("meta.json"), b"{}").unwrap();
    }

    super::retire::retire_imported_databases(&env.store, &env.settings).await;

    for (path, index) in thread_dbs.iter().zip(&indexes) {
        if imported {
            assert_moved_with_companions(path);
        } else {
            assert!(path.exists());
        }
        assert_eq!(index.exists(), !imported);
    }
}

/// A database at a configured path moves into a `legacy/` folder beside it, so that the move stays
/// on one filesystem.
#[rstest]
#[tokio::test]
async fn a_configured_history_db_moves_into_a_legacy_folder_beside_it(#[future(awt)] env: Env) {
    let mut env = env;
    let elsewhere = env.tmp.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    env.settings.db_path =
        DbLocation::File(AbsPathBuf::new(elsewhere.join("old-history.db")).unwrap());
    write_legacy_history_db(env.history_db_path(), &sample_history("echo from-elsewhere"));

    env.migrate(KeySource::KeyFile).await.unwrap();

    assert!(!env.history_db_path().exists());
    assert!(elsewhere.joined("legacy").joined("old-history.db").exists());
    assert!(!env.settings.data_dir.join("legacy").exists());
}

/// After the moves, a `store.db` that replaces a deleted one starts with empty history.
///
/// The deleted `store.db` held the record of each import, so the moves are what keep the old
/// databases out of the new `store.db`.
#[rstest]
#[tokio::test]
async fn deleting_store_db_after_the_moves_imports_nothing_again(#[future(awt)] env: Env) {
    let mut env = env;
    write_legacy_history_db(env.history_db_path(), &sample_history("echo imported-once"));
    env.migrate(KeySource::KeyFile).await.unwrap();
    assert_eq!(env.history_count().await, 1);

    env.store.sqlite().close().await;
    remove_database_files(&env.store_db_path()).await;
    env.store = SqliteStore::open(&env.settings).await.unwrap();
    env.migrate(KeySource::KeyFile).await.unwrap();

    assert_eq!(env.history_count().await, 0);
}

#[rstest]
#[tokio::test]
async fn a_task_with_nothing_pending_has_finished_already(#[future(awt)] env: Env) {
    let task = env.spawn_task(&paseto_v4::Key::generate()).await;

    assert!(!task.is_running());
    assert_eq!(task.progress(), LegacyMigrationSnapshot::default());
    let unchanged = HistoryMigrationOutcome::Migrated(HistoryMigrationStats::default());
    assert_eq!(task.history_migrated().await, unchanged);
    let nothing = MigrationOutcome::Migrated(LegacyMigrationStats::default());
    assert_eq!(task.finished().await, nothing);
}

/// A task reports the end of its history step while its thread step is still running.
#[cfg(feature = "ai")]
#[rstest]
#[tokio::test]
async fn a_task_reports_migrated_history_before_the_thread_step_ends(#[future(awt)] env: Env) {
    let key = paseto_v4::Key::generate();
    let entry = sample_history("echo migrated-first");
    push_legacy_history_record(&env.store, env.host_id, &key, &entry).await;
    // The thread step waits up to 5 seconds for this lock, so the test waits for less.
    let threads = LegacyThreadsDbLock::create(&env.settings.threads_db_path());

    let task = env.spawn_task(&key).await;
    let history = tokio::time::timeout(Duration::from_secs(3), task.history_migrated()).await;

    let history = history.expect("the task waited for the thread step");
    let HistoryMigrationOutcome::Migrated(stats) = history else {
        panic!("the history step failed");
    };
    assert_eq!(stats.migrated_records, 1);
    assert_eq!(env.history_command(&entry).await.as_deref(), Some("echo migrated-first"));
    assert!(task.is_running(), "the thread step ended before the task reported history");
    drop(threads);
    assert!(matches!(task.finished().await, MigrationOutcome::Migrated(_)));
}

/// A task whose history step finished reports that step as migrated, even if a later step fails.
#[rstest]
#[tokio::test]
async fn a_task_reports_migrated_history_if_a_later_step_fails(#[future(awt)] env: Env) {
    let key = paseto_v4::Key::generate();
    push_legacy_history_record(&env.store, env.host_id, &key, &sample_history("echo kept")).await;
    push_legacy_unsupported_record(&env.store, env.host_id, &key, "future-widget").await;
    let conn = rusqlite::Connection::open(env.store_db_path()).unwrap();
    conn.execute_batch(
        "create trigger fail_marking_skipped before update of skipped on store begin
             select raise(abort, 'injected failure');
         end",
    )
    .unwrap();

    let task = env.spawn_task(&key).await;

    assert_eq!(task.finished().await, MigrationOutcome::Failed);
    let HistoryMigrationOutcome::Migrated(stats) = task.history_migrated().await else {
        panic!("the history step failed");
    };
    assert_eq!(stats.migrated_records, 1);
}

/// A running task counts the legacy records of every tag, and reports what each step migrated.
#[rstest]
#[tokio::test]
async fn a_task_counts_the_legacy_records_of_every_tag(#[future(awt)] env: Env) {
    let key = paseto_v4::Key::generate();
    let pending = env.push_legacy_records_of_every_tag(&key).await;
    let lock = StoreWriteLock::hold(&env.store_db_path());

    let task = env.spawn_task(&key).await;

    assert!(task.is_running());
    let counted = tokio::time::timeout(Duration::from_secs(1), async {
        while task.progress().total == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    counted.await.expect("the task never counted the pending records");
    assert_eq!(task.progress(), LegacyMigrationSnapshot {
        processed: 0,
        total: pending,
    });
    drop(lock);

    let MigrationOutcome::Migrated(stats) = task.finished().await else {
        panic!("the migration failed");
    };
    assert_eq!(stats.small_tags.migrated, 2);
    assert_eq!(stats.history.migrated_records, 1);
    assert_eq!(stats.unsupported_tags, 1);
    #[cfg(feature = "ai")]
    assert_eq!(stats.ai_sessions.migrated, 1);
    assert_eq!(task.progress(), LegacyMigrationSnapshot {
        processed: pending,
        total: pending,
    });
    assert!(!task.is_running());
    assert!(!env.store.has_any_legacy_payloads().await.unwrap());
}

#[rstest]
#[tokio::test]
async fn a_failed_task_leaves_the_legacy_data_pending(#[future(awt)] env: Env) {
    let key = paseto_v4::Key::generate();
    env.push_legacy_records_of_every_tag(&key).await;
    let _block = LegacyMigrationWriteBlock::install(&env.store_db_path());

    let task = env.spawn_task(&key).await;

    assert_eq!(task.finished().await, MigrationOutcome::Failed);
    assert_eq!(task.history_migrated().await, HistoryMigrationOutcome::Failed);
    assert!(!task.is_running());
    assert!(env.store.has_any_legacy_payloads().await.unwrap());
}
