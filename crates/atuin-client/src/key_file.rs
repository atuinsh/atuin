//! Replacing the encryption key file.

use atuin_common::encryption::paseto_v4;

use crate::record::sqlite_store::SqliteStore;
use crate::settings::Settings;

/// The reasons that [`replace_key`] can fail.
#[derive(Debug, thiserror::Error)]
pub enum ReplaceKeyError {
    /// The current key can still read legacy records that aren't migrated, and the new key can't.
    #[error(
        "{count} records of an earlier Atuin version aren't migrated yet; run any Atuin command \
         to migrate them, then change the key"
    )]
    PendingLegacyData {
        count: u64,
    },
    /// Writing the key file or updating the store failed.
    #[error(transparent)]
    Other(#[from] eyre::Report),
}

/// Replaces the key file with `key`, and retries the records that the previous key couldn't read.
///
/// Fails with [`ReplaceKeyError::PendingLegacyData`] if the current key file holds a different key
/// and legacy records are still waiting to be migrated. The key file stays unchanged in that case.
pub async fn replace_key(
    settings: &Settings,
    store: &SqliteStore,
    key: &paseto_v4::Key,
) -> Result<(), ReplaceKeyError> {
    let key_path = &settings.key_path;

    if !key_path.exists() {
        key.try_write_path(key_path).map_err(eyre::Report::from)?;
        store.record_key_and_clear_wrong_key(&key.key_id()).await?;
        return Ok(());
    }

    // A key file that can't be loaded can't read any pending legacy data either.
    if let Ok(current_key) = paseto_v4::Key::try_load_from_path(key_path) {
        if current_key == *key {
            store.note_key_and_clear_wrong_key(&key.key_id()).await?;
            return Ok(());
        }

        // The count includes the thread records that a build without the `ai` feature leaves
        // pending, because an `ai`-enabled build couldn't read them under the new key.
        let count = store.legacy_payload_count_for_any_build().await?;
        if count > 0 {
            return Err(ReplaceKeyError::PendingLegacyData { count });
        }
    }

    key.overwrite_path(key_path).map_err(eyre::Report::from)?;
    store.record_key_and_clear_wrong_key(&key.key_id()).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use atuin_common::encryption::paseto_v4;
    use atuin_common::env::MockEnv;
    #[cfg(unix)]
    use atuin_common::test_utils::ReadOnlyTree;
    use atuin_common::utils::uuid_v7;
    use atuin_domain::record::{HostId, RecordId, RecordSeriesKey, RecordTag, RecordVersion};
    use rstest::{fixture, rstest};
    use tempfile::TempDir;

    use super::{ReplaceKeyError, replace_key};
    use crate::database::Sqlite;
    use crate::history::History;
    use crate::history::store::HistoryStore;
    use crate::legacy_migration::test_support::{
        PendingLegacyRecord, push_legacy_history_record, sample_history,
    };
    use crate::record::sqlite_store::SqliteStore;
    use crate::record::{SkipReason, SkippedRecord};
    use crate::settings::Settings;

    struct KeyFixture {
        tmp: TempDir,
        settings: Settings,
        store: SqliteStore,
    }

    #[fixture]
    async fn key_fixture() -> KeyFixture {
        let tmp = tempfile::tempdir().unwrap();
        let settings = {
            let env = MockEnv::install();
            env.set("ATUIN_HOME", tmp.path());
            Settings::builder()
                .expect("could not build settings builder")
                .build()
                .expect("could not build settings")
                .try_deserialize::<Settings>()
                .expect("could not deserialize settings")
        };
        std::fs::create_dir_all(settings.key_path.parent().unwrap()).unwrap();
        let store = SqliteStore::new(settings.store_path(), Duration::from_secs(5)).await.unwrap();
        KeyFixture {
            tmp,
            settings,
            store,
        }
    }

    fn skipped_history(host: HostId, idx: u64, reason: SkipReason) -> SkippedRecord {
        SkippedRecord {
            id: RecordId(uuid_v7()),
            idx,
            host,
            tag: RecordTag::History,
            timestamp: 0,
            version: RecordVersion::V2,
            reason,
        }
    }

    #[rstest]
    #[tokio::test]
    async fn without_a_key_file_writes_the_key_and_leaves_pending_data(
        #[future(awt)] key_fixture: KeyFixture,
    ) {
        let f = key_fixture;
        let old_key = paseto_v4::Key::generate();
        let new_key = paseto_v4::Key::generate();
        let entry = sample_history("echo preserve-legacy-when-key-absent");
        push_legacy_history_record(&f.store, HostId(uuid_v7()), &old_key, &entry).await;

        assert!(!f.settings.key_path.exists());

        replace_key(&f.settings, &f.store, &new_key).await.unwrap();

        assert_eq!(paseto_v4::Key::try_load_from_path(&f.settings.key_path).unwrap(), new_key);
        assert_eq!(f.store.legacy_payload_count().await.unwrap(), 1);
        assert!(f.store.skipped_counts().await.unwrap().is_empty());
    }

    #[rstest]
    #[tokio::test]
    async fn refuses_if_the_current_key_can_still_read_pending_data(
        #[future(awt)] key_fixture: KeyFixture,
        #[values(PendingLegacyRecord::History, PendingLegacyRecord::Thread)]
        pending: PendingLegacyRecord,
    ) {
        let f = key_fixture;
        let old_key = paseto_v4::Key::try_load_or_generate(&f.settings.key_path).unwrap();
        let new_key = paseto_v4::Key::generate();
        pending.push(&f.store, HostId(uuid_v7()), &old_key).await;

        let result = replace_key(&f.settings, &f.store, &new_key).await;

        assert!(
            matches!(result, Err(ReplaceKeyError::PendingLegacyData { count: 1 })),
            "{result:?}"
        );
        assert_eq!(paseto_v4::Key::try_load_from_path(&f.settings.key_path).unwrap(), old_key);
        assert_eq!(f.store.legacy_payload_count_for_any_build().await.unwrap(), 1);
    }

    /// A read-only store can't migrate its legacy payloads, so they stay pending and the key file
    /// keeps the current key.
    #[cfg(unix)]
    #[rstest]
    #[tokio::test]
    async fn keeps_the_key_file_if_a_read_only_store_holds_legacy_payloads(
        #[future(awt)] key_fixture: KeyFixture,
    ) {
        let f = key_fixture;
        let old_key = paseto_v4::Key::try_load_or_generate(&f.settings.key_path).unwrap();
        let entry = sample_history("echo pending-on-a-read-only-store");
        push_legacy_history_record(&f.store, HostId(uuid_v7()), &old_key, &entry).await;
        let read_only_dir = f.tmp.path().join("read-only");
        std::fs::create_dir(&read_only_dir).unwrap();
        for suffix in ["", "-wal", "-shm"] {
            let mut file = f.settings.store_path().into_os_string();
            file.push(suffix);
            let mut copy = read_only_dir.join("store.db").into_os_string();
            copy.push(suffix);
            std::fs::copy(file, copy).unwrap();
        }
        let Some(_locked) = ReadOnlyTree::lock(&read_only_dir) else {
            return;
        };
        let read_only_store =
            SqliteStore::new(read_only_dir.join("store.db"), Duration::from_secs(5)).await.unwrap();
        assert!(read_only_store.is_read_only());

        let new_key = paseto_v4::Key::generate();
        let result = replace_key(&f.settings, &read_only_store, &new_key).await;

        assert!(matches!(result, Err(ReplaceKeyError::PendingLegacyData { count: 1 })));
        assert_eq!(paseto_v4::Key::try_load_from_path(&f.settings.key_path).unwrap(), old_key);
    }

    #[rstest]
    #[tokio::test]
    async fn a_new_key_with_no_pending_data_clears_wrong_key_rows(
        #[future(awt)] key_fixture: KeyFixture,
    ) {
        let f = key_fixture;
        let old_key = paseto_v4::Key::generate();
        let new_key = paseto_v4::Key::generate();
        old_key.try_write_path(&f.settings.key_path).unwrap();
        let host = HostId(uuid_v7());
        f.store.push_skipped(&[skipped_history(host, 0, SkipReason::WrongKey)]).await.unwrap();

        replace_key(&f.settings, &f.store, &new_key).await.unwrap();

        assert_eq!(paseto_v4::Key::try_load_from_path(&f.settings.key_path).unwrap(), new_key);
        assert_eq!(f.store.skipped_counts().await.unwrap().wrong_key, 0);
        let retry = f.store.retry_series().await.unwrap();
        assert_eq!(retry, [RecordSeriesKey::new(host, RecordTag::History)]);
    }

    #[rstest]
    #[tokio::test]
    async fn a_corrupt_key_file_is_overwritten_and_wrong_key_rows_are_cleared(
        #[future(awt)] key_fixture: KeyFixture,
    ) {
        let f = key_fixture;
        std::fs::write(&f.settings.key_path, b"not a valid key").unwrap();
        let new_key = paseto_v4::Key::generate();
        let host = HostId(uuid_v7());
        f.store
            .push_skipped(&[
                skipped_history(host, 0, SkipReason::WrongKey),
                skipped_history(host, 1, SkipReason::Corrupt),
            ])
            .await
            .unwrap();

        replace_key(&f.settings, &f.store, &new_key).await.unwrap();

        assert_eq!(paseto_v4::Key::try_load_from_path(&f.settings.key_path).unwrap(), new_key);
        let counts = f.store.skipped_counts().await.unwrap();
        assert_eq!(counts.wrong_key, 0);
        assert_eq!(counts.corrupt, 1);
        let retry = f.store.retry_series().await.unwrap();
        assert!(retry.contains(&RecordSeriesKey::new(host, RecordTag::History)));
    }

    #[derive(Clone, Copy)]
    enum PriorKeyMeta {
        Unrecorded,
        DifferentKey,
    }

    #[rstest]
    #[case::unrecorded_last_key(PriorKeyMeta::Unrecorded)]
    #[case::different_last_key(PriorKeyMeta::DifferentKey)]
    #[tokio::test]
    async fn replace_key_clears_wrong_key_rows_when_key_file_is_absent(
        #[future(awt)] key_fixture: KeyFixture,
        #[case] prior_key_meta: PriorKeyMeta,
    ) {
        let f = key_fixture;
        let new_key = paseto_v4::Key::generate();
        let host = HostId(uuid_v7());
        if matches!(prior_key_meta, PriorKeyMeta::DifferentKey) {
            let old_key = paseto_v4::Key::generate();
            f.store.note_key_and_clear_wrong_key(&old_key.key_id()).await.unwrap();
        }
        f.store
            .push_skipped(&[
                skipped_history(host, 0, SkipReason::WrongKey),
                skipped_history(host, 1, SkipReason::Corrupt),
            ])
            .await
            .unwrap();

        replace_key(&f.settings, &f.store, &new_key).await.unwrap();

        assert_eq!(paseto_v4::Key::try_load_from_path(&f.settings.key_path).unwrap(), new_key);
        let counts = f.store.skipped_counts().await.unwrap();
        assert_eq!(counts.wrong_key, 0);
        assert_eq!(counts.corrupt, 1);
        let retry = f.store.retry_series().await.unwrap();
        assert_eq!(retry, [RecordSeriesKey::new(host, RecordTag::History)]);
    }

    #[rstest]
    #[tokio::test]
    async fn replace_key_switches_existing_key_without_reencrypting(
        #[future(awt)] key_fixture: KeyFixture,
    ) {
        let f = key_fixture;
        let old_key = paseto_v4::Key::generate();
        let new_key = paseto_v4::Key::generate();
        old_key.try_write_path(&f.settings.key_path).unwrap();

        let remote_host = HostId(uuid_v7());
        let history_store = HistoryStore::new(f.store.clone(), HostId(uuid_v7()));
        let entry: History = sample_history("echo stays-decoded");
        history_store.push(&entry).await.unwrap();
        f.store
            .push_skipped(&[
                skipped_history(remote_host, 0, SkipReason::WrongKey),
                skipped_history(remote_host, 1, SkipReason::Corrupt),
                skipped_history(remote_host, 2, SkipReason::UnknownVersion),
            ])
            .await
            .unwrap();

        replace_key(&f.settings, &f.store, &new_key).await.unwrap();

        assert_eq!(paseto_v4::Key::try_load_from_path(&f.settings.key_path).unwrap(), new_key);
        let counts = f.store.skipped_counts().await.unwrap();
        assert_eq!(counts.wrong_key, 0);
        assert_eq!(counts.corrupt, 1);
        assert_eq!(counts.unknown_version, 1);
        let retry = f.store.retry_series().await.unwrap();
        assert!(retry.contains(&RecordSeriesKey::new(remote_host, RecordTag::History)));
        let db = Sqlite::from_store(&f.store);
        assert_eq!(
            db.load(entry.id).await.unwrap().map(|h| h.command),
            Some("echo stays-decoded".to_owned())
        );
    }
}
