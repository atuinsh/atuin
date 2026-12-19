//! Moving the legacy databases whose data `store.db` holds into `legacy/` folders.
//!
//! Each legacy database moves into a `legacy/` folder beside it, so that the move stays on one
//! filesystem. Atuin keeps every legacy database. If `store.db` turns out to have a problem, the
//! user can then go back to an earlier version.

use std::path::{Path, PathBuf};

use atuin_common::db::sqlite::move_database_into;
use atuin_common::path::{AbsPathBuf, is_same_path_async};
use tokio::sync::OnceCell;
use tracing::{info, warn};

use crate::record::sqlite_store::{LegacyDatabase, SqliteStore};
use crate::settings::{DbLocation, Settings};

/// Moves the database at `path` into the `legacy/` folder beside it, with its `-wal` and `-shm`
/// files.
///
/// A failed move leaves the database at `path` and logs a warning, so that a later call can move
/// the database.
pub async fn retire_database(path: &Path) {
    let dir = path.with_file_name("legacy");
    match move_database_into(path, &dir).await {
        Ok(Some(moved)) => {
            info!(
                from = %path.display(),
                to = %moved.display(),
                "moved an imported legacy database"
            );
        }
        Ok(None) => {}
        Err(err) => warn!(
            ?err,
            path = %path.display(),
            "could not move an imported legacy database, so the next run will try again"
        ),
    }
}

/// Moves each legacy database whose data `store` holds into the `legacy/` folder beside it.
///
/// Returns without moving anything if `store` is read-only.
pub(super) async fn retire_imported_databases(store: &SqliteStore, settings: &Settings) {
    if store.is_read_only() {
        return;
    }

    let store_db = settings.store_path();
    // The first open of `store.db` imports `records.db`, whose records hold the data of `kv.db` and
    // `scripts.db`.
    if exists(&store_db).await {
        let record_store_dbs =
            [&settings.record_store_path, &settings.kv.db_path, &settings.scripts.db_path];
        for path in record_store_dbs.into_iter().filter_map(DbLocation::file) {
            if exists(path).await {
                retire_unless_store_db(path, &store_db).await;
            }
        }
    }
    retire_once_imported(store, LegacyDatabase::History, settings.db_path.file(), &store_db).await;
    let thread_dbs = thread_databases(settings);
    remove_thread_search_indexes(store, &thread_dbs).await;
    retire_once_imported(store, LegacyDatabase::Threads, &thread_dbs, &store_db).await;
}

/// Deletes the search index that earlier versions built beside each threads database of `paths`,
/// if `store` marks the threads imported.
///
/// The daemon builds the search index of `store.db` from `store.db` alone, so the old indexes only
/// take space.
async fn remove_thread_search_indexes(
    store: &SqliteStore,
    paths: impl IntoIterator<Item = impl AsRef<Path>>,
) {
    let imported = OnceCell::new();
    for path in paths {
        let path = path.as_ref();
        // Earlier versions put the index beside the file that a link to the database names.
        let index = AbsPathBuf::canonicalize_async(path)
            .await
            .map_or_else(|_| path.to_owned(), Into::into)
            .with_added_extension("search");
        if exists(&index).await
            && *imported.get_or_init(|| is_imported(store, LegacyDatabase::Threads)).await
        {
            match tokio::fs::remove_dir_all(&index).await {
                Ok(()) => info!(path = %index.display(), "deleted a legacy thread search index"),
                Err(err) => warn!(
                    ?err,
                    path = %index.display(),
                    "could not delete a legacy thread search index, so the next run will try again"
                ),
            }
        }
    }
}

/// Moves each database of `paths` that exists, if `store` marks `database` imported.
///
/// The function queries `store` only if one of the databases exists, so that a run after the
/// moves skips the query.
async fn retire_once_imported(
    store: &SqliteStore,
    database: LegacyDatabase,
    paths: impl IntoIterator<Item = impl AsRef<Path>>,
    store_db: &Path,
) {
    let imported = OnceCell::new();
    for path in paths {
        let path = path.as_ref();
        if exists(path).await && *imported.get_or_init(|| is_imported(store, database)).await {
            retire_unless_store_db(path, store_db).await;
        }
    }
}

/// Returns whether `store` marks `database` imported, or logs a warning and returns `false` if the
/// query fails.
async fn is_imported(store: &SqliteStore, database: LegacyDatabase) -> bool {
    store.legacy_database_imported(database).await.unwrap_or_else(|err| {
        warn!(
            ?err,
            ?database,
            "could not check whether store.db imported a legacy database, so the next run will \
             try again to move the database"
        );
        false
    })
}

/// Moves the database at `path`, unless `path` names `store_db`.
///
/// A database setting can name `store.db`. For example, a user can point `db_path` at it.
async fn retire_unless_store_db(path: &Path, store_db: &Path) {
    if !is_same_path_async(path, store_db).await {
        retire_database(path).await;
    }
}

async fn exists(path: impl AsRef<Path>) -> bool {
    tokio::fs::try_exists(path).await.unwrap_or(false)
}

#[cfg(feature = "ai")]
fn thread_databases(settings: &Settings) -> [PathBuf; 3] {
    crate::ai_session::legacy_sidecar_candidates(settings)
}

/// Returns an empty list, because builds without the `ai` feature never import the threads
/// databases.
#[cfg(not(feature = "ai"))]
const fn thread_databases(_: &Settings) -> [PathBuf; 0] {
    []
}
