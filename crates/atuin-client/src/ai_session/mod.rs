use std::path::PathBuf;

use crate::record::sqlite_store::{LegacyDatabase, SqliteStore};
use crate::settings::Settings;

pub mod model;
pub use model::*;
mod store;
pub use store::*;
mod database;
pub use database::*;
#[cfg(all(feature = "ai", feature = "sync"))]
mod sync;
#[cfg(all(feature = "ai", feature = "sync"))]
pub(crate) use sync::Threads;

/// The legacy sidecar file that `atuin config enable smolqlite` created.
///
/// The `atuin config enable smolqlite` of earlier versions replaced `threads.db` with this file, so
/// this file holds the newest checkpoints.
const LEGACY_PACKED_SIDECAR: &str = "threads-smolqlite.db";

/// The oldest legacy sidecar file name, which [`legacy_sidecar_candidates`] lists last.
const LEGACY_SIDECAR: &str = "ai_session_sidecar.db";

/// Returns the paths of the legacy sidecar database files that exist, newest first, unless `store`
/// imported them already.
///
/// `threads-smolqlite.db` comes first, then `threads.db`, then `ai_session_sidecar.db`, so that the
/// checkpoints of the newest file win when a migration copies several.
pub async fn pending_legacy_sidecar_paths(
    settings: &Settings,
    store: &SqliteStore,
) -> sqlx::Result<Vec<PathBuf>> {
    if store.legacy_database_imported(LegacyDatabase::Threads).await? {
        return Ok(Vec::new());
    }
    Ok(legacy_sidecar_paths(settings))
}

/// Returns the paths at which earlier versions kept the legacy sidecar databases, newest first.
#[must_use]
pub fn legacy_sidecar_candidates(settings: &Settings) -> [PathBuf; 3] {
    [
        settings.data_dir.join(LEGACY_PACKED_SIDECAR),
        settings.threads_db_path(),
        settings.data_dir.join(LEGACY_SIDECAR),
    ]
}

/// Returns the paths of the legacy sidecar database files that exist, newest first.
fn legacy_sidecar_paths(settings: &Settings) -> Vec<PathBuf> {
    legacy_sidecar_candidates(settings).into_iter().filter(|path| path.exists()).collect()
}

/// Returns whether the store at [`Settings::store_path`] contains any stored thread session.
///
/// Opens the database read-only and returns `Ok(false)` when the file does not exist yet.
pub async fn has_threads(settings: &Settings) -> Result<bool, DbError> {
    let store_path = settings.store_path();
    if !store_path.exists() {
        return Ok(false);
    }
    AiSessionDatabase::open_read_only(store_path).await?.has_sessions().await
}

#[cfg(test)]
mod tests {
    use atuin_common::path::AbsPathBuf;

    use super::*;

    /// Every legacy sidecar file that exists is listed, newest first, so that the newest
    /// checkpoints win and every file is migrated and removed in one pass.
    #[rstest::rstest]
    #[case::none(&[], &[])]
    #[case::oldest_name(&[LEGACY_SIDECAR], &[LEGACY_SIDECAR])]
    #[case::threads_db_name(&["threads.db"], &["threads.db"])]
    #[case::smolqlite_name(&[LEGACY_PACKED_SIDECAR], &[LEGACY_PACKED_SIDECAR])]
    #[case::both_older_names(&[LEGACY_SIDECAR, "threads.db"], &["threads.db", LEGACY_SIDECAR])]
    #[case::all(&[LEGACY_SIDECAR, "threads.db", LEGACY_PACKED_SIDECAR], &[
        LEGACY_PACKED_SIDECAR,
        "threads.db",
        LEGACY_SIDECAR
    ])]
    fn legacy_sidecar_paths_lists_each_existing_file_newest_first(
        #[case] present: &[&str],
        #[case] expected: &[&str],
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::utc();
        settings.data_dir = AbsPathBuf::new(dir.path().to_path_buf()).unwrap();
        for name in present {
            std::fs::write(dir.path().join(name), b"legacy").unwrap();
        }

        let expected: Vec<_> = expected.iter().map(|name| dir.path().join(name)).collect();
        assert_eq!(legacy_sidecar_paths(&settings), expected);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn has_threads_reads_store_db_and_handles_missing_file() {
        use atuin_common::harnesstools::session::{Content, Role};
        use atuin_domain::record::RecordId;
        use jiff::Timestamp;

        use crate::record::sqlite_store::SqliteStore;
        use crate::settings::test_local_timeout;

        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::utc();
        settings.data_dir = AbsPathBuf::new(dir.path().to_path_buf()).unwrap();

        assert!(!has_threads(&settings).await.unwrap());

        let store = SqliteStore::new(settings.store_path(), test_local_timeout()).await.unwrap();
        let db = AiSessionDatabase::from_store(&store).unwrap();
        assert!(!has_threads(&settings).await.unwrap());

        let msg = Message::builder()
            .id(RecordId(atuin_common::utils::uuid_v7()))
            .session(HarnessSession {
                harness: HarnessKind::ClaudeCode,
                session: NativeSessionId::from("s1".to_owned()),
            })
            .source_id(SourceId::from("m1".to_owned()))
            .timestamp(Timestamp::UNIX_EPOCH)
            .role(Role::User)
            .content(vec![Content::Text("hello".to_owned())])
            .build();
        db.append(&msg).await.unwrap();
        assert!(has_threads(&settings).await.unwrap());
    }
}
