//! Creating `store.db` from the `records.db` of earlier versions.
//!
//! `store.db` is built under a temporary name and renamed into place once it holds every row of
//! `records.db`, so a `store.db` that exists is always complete. A lock file beside `store.db` lets
//! one process build it while the others wait. `records.db` is only read.

use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Duration;

use atuin_common::db;
use atuin_common::db::sqlite::{Journaling, Sqlite, read_only_uri};
use atuin_common::path::AbsPath;
use easy_cast::Conv;
use eyre::{Context as _, Result, eyre};
use tracing::instrument;

use super::SqliteStore;
use crate::settings::{DbLocation, Settings};

impl SqliteStore {
    /// Opens the store at [`Settings::store_path`], creating it on the first open.
    ///
    /// The first open imports the record store at [`Settings::record_store_path`], which earlier
    /// versions used. See [`Self::open_or_import`].
    pub async fn open(settings: &Settings) -> Result<Self> {
        let store_path = settings.store_path();
        if tokio::fs::try_exists(&store_path).await? {
            return Self::new(&store_path, settings.local_timeout).await;
        }
        let legacy_records = match &settings.record_store_path {
            DbLocation::File(path) => Some(path.as_abs_path()),
            DbLocation::Url(url) => {
                warn!(
                    url = url.as_str(),
                    "the record store of an earlier version is configured as a URL, so it won't \
                     be imported"
                );
                None
            }
        };
        Self::open_or_import(&store_path, legacy_records, settings.local_timeout).await
    }

    /// Opens the store at `store_path`, creating it on the first open.
    ///
    /// The first open imports every record of `legacy_records`, the record store of earlier
    /// versions, if that file exists. Later opens leave `legacy_records` alone, and no open ever
    /// writes to it.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn open_or_import(
        store_path: &Path,
        legacy_records: Option<&AbsPath>,
        timeout: Duration,
    ) -> Result<Self> {
        if !tokio::fs::try_exists(store_path).await? {
            create_store(store_path, legacy_records, timeout).await?;
        }
        Self::new(store_path, timeout).await
    }

    /// Copies every row of the `store` table of the legacy record store at `legacy_records` into
    /// this store.
    ///
    /// Each record keeps its ciphertext in `legacy_store_payloads` until a legacy migration decodes
    /// or skips it. A record with empty ciphertext is logged as corrupt. A row whose id or host
    /// isn't a UUID is left out with its ciphertext, and a warning counts the rows left out.
    async fn import_legacy_records(&self, legacy_records: &AbsPath) -> Result<()> {
        let uri = read_only_uri(legacy_records)
            .ok_or_else(|| eyre!("{} isn't a valid Unicode path", legacy_records.display()))?;
        // `ATTACH` applies to one connection, so every statement runs on this one.
        let mut conn = self.sqlite.pool().acquire().await?;
        db::query("attach database ?1 as legacy").bind(uri).execute(&mut *conn).await?;

        let has_store: bool = db::query_scalar(
            "select exists (select 1 from legacy.sqlite_master where type = 'table' and name = \
             'store')",
        )
        .fetch_one(&mut *conn)
        .await?;
        if has_store {
            // Every statement reads `legacy.store` in one transaction, so they all see the same
            // rows even if an older Atuin is writing to `records.db`.
            db::query("begin").execute(&mut *conn).await?;
            db::query(INTERN_LEGACY_HOSTS_SQL).execute(&mut *conn).await?;
            db::query(INTERN_LEGACY_TAGS_SQL).execute(&mut *conn).await?;
            let imported =
                db::query(IMPORT_LEGACY_LOG_SQL).execute(&mut *conn).await?.rows_affected();
            db::query(IMPORT_LEGACY_PAYLOADS_SQL).execute(&mut *conn).await?;
            let legacy_rows: i64 =
                db::query_scalar("select count(1) from legacy.store").fetch_one(&mut *conn).await?;
            db::query("commit").execute(&mut *conn).await?;
            let malformed = u64::conv(legacy_rows).saturating_sub(imported);
            if malformed > 0 {
                warn!(
                    malformed,
                    "left out the records of the earlier version's record store whose id or host \
                     isn't a UUID"
                );
            }
        }

        db::query("detach database legacy").execute(&mut *conn).await?;
        Ok(())
    }
}

/// Decodes the hyphenated hexadecimal text in the column `$column` of the legacy row `l` into
/// bytes. A UUID decodes into 16 bytes, and text that isn't hexadecimal decodes into null.
macro_rules! legacy_uuid_sql {
    ($column:literal) => {
        concat!("unhex(l.", $column, ", '-')")
    };
}

/// The condition that the id and the host of the legacy row `l` are UUIDs.
macro_rules! importable_legacy_row_sql {
    () => {
        concat!(
            "length(",
            legacy_uuid_sql!("id"),
            ") is 16 and length(",
            legacy_uuid_sql!("host"),
            ") is 16"
        )
    };
}

/// Interns the hosts of `legacy.store` that are UUIDs.
///
/// The statement reads only the host column, so that SQLite reads the legacy `record_uniq` index
/// in place of the table. A host whose rows all have a malformed id stays unused.
const INTERN_LEGACY_HOSTS_SQL: &str = concat!(
    "insert or ignore into record_hosts (host)
     select distinct ",
    legacy_uuid_sql!("host"),
    " from legacy.store l where length(",
    legacy_uuid_sql!("host"),
    ") is 16"
);

/// Interns the tags of the rows of `legacy.store` whose host is a UUID.
///
/// The statement reads only the host and tag columns, for the reason that
/// [`INTERN_LEGACY_HOSTS_SQL`] gives.
const INTERN_LEGACY_TAGS_SQL: &str = concat!(
    "insert or ignore into record_tags (tag)
     select distinct l.tag from legacy.store l where length(",
    legacy_uuid_sql!("host"),
    ") is 16"
);

/// Copies the importable rows of `legacy.store` into the log, after their hosts and tags are
/// interned.
const IMPORT_LEGACY_LOG_SQL: &str = concat!(
    "insert into store (id, idx, host, tag, timestamp, version, skipped)
         select ",
    legacy_uuid_sql!("id"),
    ", l.idx, (select id from record_hosts where host = ",
    legacy_uuid_sql!("host"),
    "), (select id from record_tags where tag = l.tag), l.timestamp, l.version,
                case when length(l.data) = 0 then 'corrupt' end
         from legacy.store l
         where ",
    importable_legacy_row_sql!()
);

/// Copies the ciphertext of the importable rows of `legacy.store`.
const IMPORT_LEGACY_PAYLOADS_SQL: &str = concat!(
    "insert into legacy_store_payloads (record_id, data, cek)
     select ",
    legacy_uuid_sql!("id"),
    ", l.data, l.cek from legacy.store l where length(l.data) > 0 and ",
    importable_legacy_row_sql!()
);

/// Creates the store at `store_path` from `legacy_records`, unless another process creates it first.
async fn create_store(
    store_path: &Path,
    legacy_records: Option<&AbsPath>,
    timeout: Duration,
) -> Result<()> {
    let lock = ImportLock::acquire(store_path).await?;
    if tokio::fs::try_exists(store_path).await? {
        // Another process created the store while this one waited for the lock.
        return Ok(());
    }

    let building = sibling(store_path, ".importing");
    // A process that stopped during a build leaves its partial store behind.
    db::sqlite::remove_database_files(&building).await;

    // Without a WAL, the finished store is the one file that the rename moves.
    let builder = Sqlite::builder(building.as_os_str())
        .journal(Some(Journaling::Delete))
        .restrict_permissions();
    let store = SqliteStore::from_builder(builder, timeout, None).await?;
    if let Some(legacy_records) = legacy_records
        && tokio::fs::try_exists(legacy_records).await?
    {
        info!(
            from = %legacy_records.display(),
            to = %store_path.display(),
            "importing the record store of an earlier version"
        );
        store.import_legacy_records(legacy_records).await.wrap_err_with(|| {
            format!("failed to import the record store at {}", legacy_records.display())
        })?;
    }
    store.sqlite.pool().close().await;

    tokio::fs::rename(&building, store_path).await?;
    lock.release().await;
    Ok(())
}

/// Returns `path` with `suffix` appended to its file name.
fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::with_capacity(path.as_os_str().len() + suffix.len());
    name.push(path);
    name.push(suffix);
    PathBuf::from(name)
}

/// An exclusive lock on building a store, held through a lock file beside the store.
struct ImportLock {
    path: PathBuf,
    file: File,
}

impl ImportLock {
    /// Waits until no other process is building the store at `store_path`, and then locks it.
    async fn acquire(store_path: &Path) -> Result<Self> {
        let path = sibling(store_path, ".import-lock");
        if let Some(dir) = path.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        tokio::task::spawn_blocking(move || {
            let file = File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)
                .wrap_err_with(|| format!("failed to open {}", path.display()))?;
            file.lock().wrap_err_with(|| format!("failed to lock {}", path.display()))?;
            Ok(Self { path, file })
        })
        .await?
    }

    /// Removes the lock file and unlocks it, after the store was created.
    ///
    /// A process that is waiting for the removed file goes on to find the store. A lock whose
    /// build failed is dropped without this call, so that the next process locks the same file.
    async fn release(self) {
        if let Err(err) = tokio::fs::remove_file(&self.path).await {
            warn!(?err, path = %self.path.display(), "failed to remove the store's import lock");
        }
        drop(self.file);
    }
}
