//! Tests for creating `store.db` from an earlier version's `records.db`.

use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::*;

/// A data directory that holds an earlier version's `records.db`.
struct LegacyDataDir {
    dir: TempDir,
    records: AbsPathBuf,
}

impl LegacyDataDir {
    fn store_path(&self) -> PathBuf {
        self.dir.path().join("store.db")
    }

    async fn open(&self) -> SqliteStore {
        SqliteStore::open_or_import(&self.store_path(), Some(&self.records), test_local_timeout())
            .await
            .unwrap()
    }

    /// Adds `record` to `records.db`, as an earlier version would.
    async fn push_to_records_db(&self, record: &Record<paseto_v4::EncryptedData>) {
        self.push_to_records_db_as(record, LegacyIds {
            id: &record.id.0.as_hyphenated().to_string(),
            host: &record.host.id.0.as_hyphenated().to_string(),
        })
        .await;
    }

    /// Adds `record` to `records.db` under the id and the host in `ids`, which can be malformed.
    async fn push_to_records_db_as(
        &self,
        record: &Record<paseto_v4::EncryptedData>,
        ids: LegacyIds<'_>,
    ) {
        let sqlite = legacy_sqlite(&self.records).await;
        let bytes = paseto_v4::EncryptedBytes::try_from(&record.data).unwrap();
        db::query(
            "insert into store(id, idx, host, tag, timestamp, version, data, cek)
             values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .bind(ids.id)
        .bind(i64::try_from(record.idx).unwrap())
        .bind(ids.host)
        .bind(record.tag.as_str())
        .bind(i64::try_from(record.timestamp).unwrap())
        .bind(record.version.as_str())
        .bind(bytes.data.as_slice())
        .bind(bytes.cek.as_slice())
        .execute(sqlite.pool())
        .await
        .unwrap();
        sqlite.pool().close().await;
    }

    /// The names of the files in the data directory.
    fn file_names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

/// The id and the host text of a row of `records.db`.
struct LegacyIds<'a> {
    id: &'a str,
    host: &'a str,
}

/// Opens the `records.db` at `path` with the migrations of earlier versions.
async fn legacy_sqlite(path: &Path) -> Sqlite {
    let sqlite =
        Sqlite::builder(path.as_os_str()).journal(Some(Journaling::Delete)).open().await.unwrap();
    #[expect(clippy::disallowed_macros, reason = "the test builds an earlier version's database")]
    sqlx::migrate!("./record-migrations").run(sqlite.pool()).await.unwrap();
    sqlite
}

#[fixture]
async fn legacy_data_dir() -> LegacyDataDir {
    let dir = tempfile::tempdir().unwrap();
    let records = AbsPathBuf::new(dir.path().join("records.db")).unwrap();
    legacy_sqlite(&records).await.pool().close().await;
    LegacyDataDir { dir, records }
}

async fn log_row_count(store: &SqliteStore) -> i64 {
    db::query_scalar("select count(*) from store").fetch_one(store.sqlite().pool()).await.unwrap()
}

/// The first open imports `records.db`. Later opens leave it alone, so a record that an earlier
/// version adds to `records.db` afterwards isn't imported.
#[rstest]
#[tokio::test]
async fn only_the_first_open_imports_records_db(#[future(awt)] legacy_data_dir: LegacyDataDir) {
    let key = paseto_v4::Key::generate();
    let host = HostId(uuid_v7());
    let first = history_record(host, 0, &key);
    legacy_data_dir.push_to_records_db(&first).await;

    let store = legacy_data_dir.open().await;
    assert!(store.contains(first.id).await.unwrap());
    assert_eq!(store.legacy_payload_count().await.unwrap(), 1);
    drop(store);

    let later = history_record(host, 1, &key);
    legacy_data_dir.push_to_records_db(&later).await;
    let store = legacy_data_dir.open().await;
    assert!(!store.contains(later.id).await.unwrap());
    assert_eq!(log_row_count(&store).await, 1);
}

/// Without a `records.db`, the first open creates an empty store. The import leaves only the
/// store's files behind.
#[rstest]
#[tokio::test]
async fn a_fresh_install_gets_an_empty_store() {
    let dir = tempfile::tempdir().unwrap();
    let records = AbsPathBuf::new(dir.path().join("records.db")).unwrap();
    let store_path = dir.path().join("store.db");

    let store = SqliteStore::open_or_import(&store_path, Some(&records), test_local_timeout())
        .await
        .unwrap();

    assert_eq!(log_row_count(&store).await, 0);
    assert!(!records.exists(), "the import must not create records.db");
    for leftover in ["store.db.import-lock", "store.db.importing"] {
        assert!(!dir.path().join(leftover).exists(), "{leftover} was left behind");
    }
}

/// A `records.db` from before the record store had a `store` table imports as an empty store.
#[rstest]
#[tokio::test]
async fn a_records_db_without_a_store_table_imports_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let records = AbsPathBuf::new(dir.path().join("records.db")).unwrap();
    let sqlite = Sqlite::builder(records.as_os_str())
        .journal(Some(Journaling::Delete))
        .open()
        .await
        .unwrap();
    db::query("create table records (id text primary key)").execute(sqlite.pool()).await.unwrap();
    sqlite.pool().close().await;

    let store = SqliteStore::open_or_import(
        &dir.path().join("store.db"),
        Some(&records),
        test_local_timeout(),
    )
    .await
    .unwrap();

    assert_eq!(log_row_count(&store).await, 0);
}

/// Processes that open the store at once import `records.db` once, and every process opens the
/// same store.
#[rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_first_opens_import_once(#[future(awt)] legacy_data_dir: LegacyDataDir) {
    const OPENS: usize = 8;
    const RECORDS: u64 = 200;

    let key = paseto_v4::Key::generate();
    let host = HostId(uuid_v7());
    for idx in 0..RECORDS {
        legacy_data_dir.push_to_records_db(&history_record(host, idx, &key)).await;
    }

    let stores = futures::future::join_all((0..OPENS).map(|_| legacy_data_dir.open())).await;

    for store in &stores {
        assert_eq!(log_row_count(store).await, i64::try_from(RECORDS).unwrap());
    }
    let leftovers: Vec<String> =
        legacy_data_dir.file_names().into_iter().filter(|name| name.contains(".import")).collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

/// A process that stopped during an import leaves a partial store under a temporary name. The
/// next open replaces it with a complete store.
#[rstest]
#[tokio::test]
async fn a_partial_import_is_replaced(#[future(awt)] legacy_data_dir: LegacyDataDir) {
    let key = paseto_v4::Key::generate();
    let record = history_record(HostId(uuid_v7()), 0, &key);
    legacy_data_dir.push_to_records_db(&record).await;
    let partial = legacy_data_dir.dir.path().join("store.db.importing");
    std::fs::write(&partial, b"a partial store").unwrap();
    std::fs::write(legacy_data_dir.dir.path().join("store.db.import-lock"), b"").unwrap();

    let store = legacy_data_dir.open().await;

    assert!(store.contains(record.id).await.unwrap());
    assert!(!partial.exists());
}

/// An import that fails leaves `store.db` uncreated, so that the next open tries again.
#[rstest]
#[tokio::test]
async fn a_failed_import_creates_no_store(#[future(awt)] legacy_data_dir: LegacyDataDir) {
    std::fs::write(&legacy_data_dir.records, b"not a database").unwrap();

    let result = SqliteStore::open_or_import(
        &legacy_data_dir.store_path(),
        Some(&legacy_data_dir.records),
        test_local_timeout(),
    )
    .await;

    assert!(result.is_err());
    assert!(!legacy_data_dir.store_path().exists());
}

/// A row of `records.db` whose id or host isn't a UUID is left out of the import with its
/// ciphertext, and the rows around it are imported.
#[rstest]
#[case::malformed_id(LegacyIds { id: "not-a-uuid", host: "0190abcd-0000-7000-8000-0000000000aa" })]
#[case::truncated_id(LegacyIds {
    id: "0190abcd-0000-7000-8000-00000000000",
    host: "0190abcd-0000-7000-8000-0000000000aa",
})]
#[case::malformed_host(LegacyIds { id: "0190abcd-0000-7000-8000-000000000001", host: "a-host" })]
#[case::empty_host(LegacyIds { id: "0190abcd-0000-7000-8000-000000000001", host: "" })]
#[tokio::test]
async fn a_row_without_a_uuid_is_left_out_of_the_import(
    #[future(awt)] legacy_data_dir: LegacyDataDir,
    #[case] malformed: LegacyIds<'_>,
) {
    let key = paseto_v4::Key::generate();
    let host = HostId(uuid_v7());
    let before = history_record(host, 0, &key);
    let after = history_record(host, 2, &key);
    legacy_data_dir.push_to_records_db(&before).await;
    legacy_data_dir.push_to_records_db_as(&history_record(host, 1, &key), malformed).await;
    legacy_data_dir.push_to_records_db(&after).await;

    let store = legacy_data_dir.open().await;

    assert!(store.contains(before.id).await.unwrap());
    assert!(store.contains(after.id).await.unwrap());
    assert_eq!(log_row_count(&store).await, 2);
    assert_eq!(legacy_payload_rows(&store).await, 2);
    let series = RecordSeriesKey::new(host, RecordTag::History);
    assert_eq!(store.last_idx(&series).await.unwrap(), Some(2));
}
