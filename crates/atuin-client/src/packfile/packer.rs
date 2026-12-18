//! Turns accumulated history into `packfile` manifest records stored in `packfile_manifests`.

use atuin_common::utils::uuid_v7;
use atuin_domain::caps::PackfileCap;
use atuin_domain::record::{RecordId, RecordSeriesKey, RecordTag, RecordVersion};
use easy_cast::Conv;
use eyre::eyre;
use sqlx::sqlite::SqlitePool;
use thiserror::Error;
use tracing::{instrument, trace};

use super::record::{PackManifestDataV1, ParsingError, load_manifest_by_record_id, store_manifest};
use crate::record::log::LogRowInsert;
use crate::record::sqlite_store::{RecordMeta, SqliteStore};

#[derive(Debug, Error)]
pub enum PackingError {
    #[error("error accessing the record store: {0}")]
    Store(eyre::Report),

    #[error("corrupt packfile manifest in the store: {0}")]
    ManifestLoad(#[from] ParsingError),
}

/// Write a `packfile` manifest record for each contiguous history run of `count` records.
///
/// Writes nothing if history records or manifests of an earlier Atuin version aren't migrated
/// yet.
#[instrument(level = "trace", skip(store), err)]
pub async fn try_pack(
    store: &SqliteStore,
    series: &RecordSeriesKey,
    cap: Option<PackfileCap>,
) -> Result<(), PackingError> {
    debug_assert!(series.tag != RecordTag::Packfile);

    // Count is the pack size. Packing waits until at least `count` unpacked records have
    // accumulated and then emits manifests of exactly that many records.
    let Some(count) = cap.map(|c| c.record_count).filter(|&n| n > 0) else {
        return Ok(());
    };

    for tag in [RecordTag::History, RecordTag::Packfile] {
        if store.has_legacy_payload_in_tag(&tag).await.map_err(PackingError::Store)? {
            trace!(%tag, "legacy records aren't migrated yet; pausing packing");
            return Ok(());
        }
    }

    let packfile_series = RecordSeriesKey::new(series.host_id, RecordTag::Packfile);
    let last_pack_idx = store.last_idx(&packfile_series).await.map_err(PackingError::Store)?;
    let last_pack = store.last_meta(&packfile_series).await.map_err(PackingError::Store)?;
    if last_pack_idx != last_pack.as_ref().map(|meta| meta.idx) {
        trace!(?last_pack_idx, "tail packfile manifest is skipped; pausing packing");
        return Ok(());
    }

    // `start` is the first unpacked source idx; `pack_idx` is the next idx in the packfile
    // stream. Both come from the same latest manifest record.
    let start = match &last_pack {
        Some(meta) => {
            let manifest = load_manifest_for_packer(store, meta.id).await?;
            manifest.end_idx + 1
        }
        None => 0,
    };
    let mut pack_idx = last_pack.map_or(0, |meta| meta.idx + 1);

    let Some(ceiling) = store.last_idx(series).await.map_err(PackingError::Store)? else {
        trace!("no history yet; nothing to pack");
        return Ok(());
    };

    if ceiling < start {
        trace!(ceiling, start, "history already packed up to the floor");
        return Ok(());
    }

    let mut cursor = start;
    while cursor <= ceiling && ceiling - cursor + 1 >= count {
        // Stop when skipped or missing rows break a contiguous run of `count` records from
        // `cursor`.
        let run = store.next_meta(series, cursor, count).await.map_err(PackingError::Store)?;
        let Some(end) = run.last().map(|meta| meta.idx) else {
            break;
        };
        if run.len() != usize::conv(count)
            || run.first().is_none_or(|meta| meta.idx != cursor)
            || end - cursor + 1 != count
        {
            break;
        }

        let manifest = PackManifestDataV1 {
            host: series.host_id,
            tag: series.tag.clone(),
            start_idx: cursor,
            end_idx: end,
        };
        let meta = RecordMeta {
            id: RecordId(uuid_v7()),
            idx: pack_idx,
            host: series.host_id,
            tag: RecordTag::Packfile,
            timestamp: u64::conv(jiff::Timestamp::now().as_nanosecond()),
            version: RecordVersion::V1,
        };

        let mut tx = store.begin_log_tx().await.map_err(PackingError::Store)?;
        let inserted =
            store_manifest(&mut tx, &meta, &manifest).await.map_err(PackingError::Store)?;
        if inserted == LogRowInsert::AlreadyPresent {
            // Dropping the transaction rolls it back.
            trace!(pack_idx, "concurrent packer already wrote manifest index; stopping");
            break;
        }
        tx.commit().await.map_err(PackingError::Store)?;

        trace!(pack_idx, start = cursor, end, "wrote packfile manifest");

        pack_idx += 1;
        cursor = end + 1;
    }

    Ok(())
}

async fn load_validated_manifest_by_record_id(
    pool: &SqlitePool,
    record_id: RecordId,
) -> Result<Option<PackManifestDataV1>, PackingError> {
    let Some(manifest) =
        load_manifest_by_record_id(pool, record_id).await.map_err(PackingError::Store)?
    else {
        return Ok(None);
    };
    let _ = manifest.record_count().map_err(ParsingError::from)?;
    Ok(Some(manifest))
}

/// Loads the validated packfile manifest for `record_id`.
async fn load_manifest_for_packer(
    store: &SqliteStore,
    record_id: RecordId,
) -> Result<PackManifestDataV1, PackingError> {
    load_validated_manifest_by_record_id(store.sqlite().pool(), record_id).await?.ok_or_else(|| {
        PackingError::Store(eyre!("missing packfile manifest payload for record {}", record_id.0))
    })
}

#[cfg(test)]
mod tests {
    use atuin_common::encryption::paseto_v4;
    use atuin_common::utils::uuid_v7;
    use atuin_domain::record::{Host, HostId, Record};
    use proptest::prelude::*;
    use rstest::{fixture, rstest};

    use super::super::record::{PackManifestData, page_manifests_for_upload};
    use super::*;
    use crate::history::store::{HistoryRecord, HistoryStore};
    use crate::legacy_migration::test_support::sample_history;
    use crate::record::{SkipReason, SkippedRecord};
    use crate::settings::test_local_timeout;

    #[fixture]
    async fn store() -> SqliteStore {
        SqliteStore::in_memory(test_local_timeout()).await.unwrap()
    }

    #[fixture]
    fn host() -> HostId {
        HostId(uuid_v7())
    }

    /// Pushes a single history log row at `idx` for packer tests.
    async fn push_history(store: &SqliteStore, host: HostId, idx: u64) {
        let mut tx = store.begin_log_tx().await.unwrap();
        tx.insert(&RecordMeta {
            id: RecordId(uuid_v7()),
            idx,
            host,
            tag: RecordTag::History,
            timestamp: 1_700_000_000_000_000_000 + idx,
            version: RecordVersion::V2,
        })
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    /// Seed a contiguous run of `count` history records, idx `0..count`.
    async fn seed_history(store: &SqliteStore, host: HostId, count: u64) {
        for idx in 0..count {
            push_history(store, host, idx).await;
        }
    }

    /// The `[start_idx, end_idx]` ranges of the manifest records currently in the store.
    async fn manifest_ranges(store: &SqliteStore, host: HostId) -> Vec<(u64, u64)> {
        let series = RecordSeriesKey::new(host, RecordTag::Packfile);
        let manifests = page_manifests_for_upload(store, &series, 0..=1000, 1000).await.unwrap();

        let mut ranges = Vec::new();
        for stored in manifests {
            let Some(record) = stored.into_wire_record().unwrap() else {
                continue;
            };

            let legacy_count: i64 = atuin_common::db::query_scalar(
                "select count(*) from legacy_store_payloads where record_id = ?1",
            )
            .bind(record.id.0.as_bytes().as_slice())
            .fetch_one(store.sqlite().pool())
            .await
            .unwrap();
            assert_eq!(
                legacy_count, 0,
                "try_pack must write manifests to packfile_manifests without legacy payloads"
            );

            let PackManifestData::V1(v1) = PackManifestData::parse(&record).unwrap();
            ranges.push((v1.start_idx, v1.end_idx));
        }
        ranges
    }

    async fn pack(store: &SqliteStore, host: HostId, count: u64) {
        try_pack(
            store,
            &RecordSeriesKey::new(host, RecordTag::History),
            Some(PackfileCap {
                version: 1,
                record_count: count,
            }),
        )
        .await
        .unwrap();
    }

    fn skipped_entry(host: HostId, tag: RecordTag, idx: u64) -> SkippedRecord {
        SkippedRecord {
            id: RecordId(uuid_v7()),
            idx,
            host,
            tag,
            timestamp: 1_700_000_000_000_000_000 + idx,
            version: RecordVersion::V1,
            reason: SkipReason::WrongKey,
        }
    }

    #[rstest]
    #[tokio::test]
    async fn skipped_hole_stops_packing_instead_of_emitting_short_manifest(
        #[future(awt)] store: SqliteStore,
        host: HostId,
    ) {
        // idx 0 is normal, idx 1 is skipped, idx 2 is normal: only 2 decoded records exist for
        // a pack size of 3, even though `last_idx` is 2.
        push_history(&store, host, 0).await;
        let hole = skipped_entry(host, RecordTag::History, 1);
        store.push_skipped([&hole]).await.unwrap();
        push_history(&store, host, 2).await;

        pack(&store, host, 3).await;
        assert!(manifest_ranges(&store, host).await.is_empty());
    }

    #[rstest]
    #[tokio::test]
    async fn interior_skipped_history_row_with_records_past_it_stops_packing(
        #[future(awt)] store: SqliteStore,
        host: HostId,
    ) {
        // idx 0, 2, 3 are decoded and idx 1 is skipped: 3 decoded records exist, but they are
        // not contiguous from cursor 0.
        push_history(&store, host, 0).await;
        let hole = skipped_entry(host, RecordTag::History, 1);
        store.push_skipped([&hole]).await.unwrap();
        push_history(&store, host, 2).await;
        push_history(&store, host, 3).await;

        pack(&store, host, 3).await;
        assert!(manifest_ranges(&store, host).await.is_empty());
    }

    #[rstest]
    #[case::at_zero(0, 3, vec![])]
    #[case::after_first_pack(2, 2, vec![(0, 1)])]
    #[tokio::test]
    async fn skipped_history_row_at_cursor_stops_packing(
        #[future(awt)] store: SqliteStore,
        host: HostId,
        #[case] skipped_idx: u64,
        #[case] pack_count: u64,
        #[case] expected_ranges: Vec<(u64, u64)>,
    ) {
        for idx in 0..skipped_idx {
            push_history(&store, host, idx).await;
        }
        let hole = skipped_entry(host, RecordTag::History, skipped_idx);
        store.push_skipped([&hole]).await.unwrap();
        for idx in (skipped_idx + 1)..=(skipped_idx + pack_count) {
            push_history(&store, host, idx).await;
        }

        pack(&store, host, pack_count).await;
        assert_eq!(manifest_ranges(&store, host).await, expected_ranges);
    }

    #[rstest]
    #[case::at_zero(0)]
    #[case::after_valid_manifest(1)]
    #[tokio::test]
    async fn skipped_tail_packfile_manifest_pauses_packing(
        #[future(awt)] store: SqliteStore,
        host: HostId,
        #[case] valid_manifests: u64,
    ) {
        let packfile_series = RecordSeriesKey::new(host, RecordTag::Packfile);
        let pack_count = 2u64;

        seed_history(&store, host, valid_manifests * pack_count).await;
        if valid_manifests > 0 {
            pack(&store, host, pack_count).await;
        }
        let before = manifest_ranges(&store, host).await;
        assert_eq!(u64::conv(before.len()), valid_manifests);

        let tail_skip = skipped_entry(host, RecordTag::Packfile, valid_manifests);
        store.push_skipped([&tail_skip]).await.unwrap();
        for idx in (valid_manifests * pack_count)..((valid_manifests + 2) * pack_count) {
            push_history(&store, host, idx).await;
        }

        pack(&store, host, pack_count).await;
        assert_eq!(manifest_ranges(&store, host).await, before);
        assert_eq!(store.last_idx(&packfile_series).await.unwrap(), Some(valid_manifests));
        assert!(store.contains(tail_skip.id).await.unwrap());
    }

    /// Packing waits until the legacy migration decodes the tail manifest, and then continues past
    /// the history that the manifest covers.
    #[rstest]
    #[tokio::test]
    async fn packing_continues_past_a_legacy_manifest_once_migrated(
        #[future(awt)] store: SqliteStore,
        host: HostId,
    ) {
        seed_history(&store, host, 4).await;
        let legacy_manifest = Record::builder()
            .host(Host::new(host))
            .version(RecordVersion::V1)
            .tag(RecordTag::Packfile)
            .idx(0)
            .data(
                PackManifestDataV1 {
                    host,
                    tag: RecordTag::History,
                    start_idx: 0,
                    end_idx: 1,
                }
                .encode()
                .unwrap(),
            )
            .build();
        store.push_legacy_record(&legacy_manifest).await.unwrap();
        let pack_series = RecordSeriesKey::new(host, RecordTag::Packfile);

        pack(&store, host, 2).await;
        assert_eq!(store.last_idx(&pack_series).await.unwrap(), Some(0));

        let _ = HistoryStore::new(store.clone(), host)
            .migrate_legacy_history(None, None, None)
            .await
            .unwrap();
        pack(&store, host, 2).await;
        assert_eq!(manifest_ranges(&store, host).await, vec![(0, 1), (2, 3)]);
    }

    /// Packing leaves legacy history alone until the legacy migration decodes the history, and
    /// then packs the history.
    #[rstest]
    #[tokio::test]
    async fn packing_waits_for_pending_history(#[future(awt)] store: SqliteStore, host: HostId) {
        let key = paseto_v4::Key::from([7u8; 32]);
        for idx in 0..2 {
            let legacy = Record::builder()
                .host(Host::new(host))
                .version(RecordVersion::V2)
                .tag(RecordTag::History)
                .idx(idx)
                .data(HistoryRecord::Create(sample_history("ls")).serialize().unwrap())
                .build()
                .encrypt(&key);
            store.push_legacy_record(&legacy).await.unwrap();
        }

        pack(&store, host, 2).await;
        assert!(manifest_ranges(&store, host).await.is_empty());

        let _ = HistoryStore::new(store.clone(), host)
            .migrate_legacy_history(Some(&key), None, None)
            .await
            .unwrap();
        pack(&store, host, 2).await;
        assert_eq!(manifest_ranges(&store, host).await, vec![(0, 1)]);
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]

        /// For any history size and any pack size, a single `try_pack` produces manifests that
        /// tile `[0, packed)` exactly -- contiguous, no gaps or overlaps -- each holding exactly
        /// `pack_count` records, never reaching past the records that exist, and leaving fewer than
        /// `pack_count` records unpacked.
        #[rstest]
        fn packing_tiles_a_maximal_prefix(count in 0u64..=40, pack_count in 1u64..=8) {
            runtime().block_on(async move {
                let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
                let host = HostId(uuid_v7());
                seed_history(&store, host, count).await;

                pack(&store, host, pack_count).await;
                let ranges = manifest_ranges(&store, host).await;

                let mut next = 0u64;
                for (start, end) in ranges {
                    assert_eq!(start, next, "manifests must tile contiguously from 0");
                    assert!(end >= start, "manifest range is inverted");
                    let size = end - start + 1;
                    assert_eq!(size, pack_count, "pack size {size} is not exactly {pack_count}");
                    next = end + 1;
                }

                assert!(next <= count, "packed {next} records beyond the {count} that exist");
                assert!(
                    count - next < pack_count,
                    "left {} unpacked, but pack size is {pack_count}",
                    count - next
                );
            });
        }

        /// Packing is idempotent and monotonic: a second call with no new history changes nothing,
        /// and packing again after more history arrives only extends coverage -- it never rewrites
        /// or drops an existing manifest.
        #[rstest]
        fn packing_is_idempotent_and_monotonic(
            first in 0u64..=25,
            extra in 0u64..=25,
            pack_count in 1u64..=6,
        ) {
            runtime().block_on(async move {
                let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
                let host = HostId(uuid_v7());

                seed_history(&store, host, first).await;
                pack(&store, host, pack_count).await;
                let after_first = manifest_ranges(&store, host).await;

                // A second pass with nothing new must be a no-op.
                pack(&store, host, pack_count).await;
                assert_eq!(
                    manifest_ranges(&store, host).await,
                    after_first,
                    "re-pack was not a no-op"
                );

                // More history arrives; existing manifests must survive verbatim as a prefix.
                for idx in first..first + extra {
                    push_history(&store, host, idx).await;
                }
                pack(&store, host, pack_count).await;
                let after_more = manifest_ranges(&store, host).await;
                assert!(
                    after_more.starts_with(&after_first),
                    "existing manifests were rewritten"
                );

                let total = first + extra;
                let packed = after_more.last().map_or(0, |&(_, end)| end + 1);
                assert!(packed <= total);
                assert!(
                    total - packed < pack_count,
                    "left {} unpacked, but pack size is {pack_count}",
                    total - packed
                );
            });
        }
    }
}
