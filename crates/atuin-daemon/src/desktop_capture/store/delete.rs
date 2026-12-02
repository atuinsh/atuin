//! Deletes the segments that match a filter, or one segment.

use tracing::warn;
use uuid::Uuid;

use super::keyspaces::{Keyspaces, Removal, retry_on_conflict};
use super::model::{DeleteFailed, Deleted, SegmentFilter, SegmentKey, Selection, StoreError};
use super::open::OpenSegments;
use super::query::{Selected, View};

/// The most segments removed in one transaction during a bulk deletion.
const SEGMENTS_PER_COMMIT: usize = 64;

/// The most orphan records removed in one transaction during a bulk deletion.
const ORPHANS_PER_COMMIT: usize = 256;

/// Deletes what `selection` names.
///
/// A filter selects every segment that [`View::segments`] lists for it, whole. The filter also
/// selects each damaged segment or record that it can select, unless the damage hides whether
/// the filter selects it. [`Deleted::undecided`] names what stays for that reason. A segment
/// key selects that segment.
///
/// Each transaction that removes something also notes that the store owes a rewrite, so that a
/// rewrite that doesn't happen at once still happens later.
///
/// A failure carries what the deletion removed before it. The removed segments leave `open`
/// whether or not the deletion fails.
pub fn delete(
    keyspaces: &Keyspaces,
    open: &OpenSegments,
    selection: &Selection,
) -> Result<Deleted, DeleteFailed> {
    let mut deleted = Deleted::default();
    let result = match selection {
        Selection::Filter(filter) => remove_matching(keyspaces, open, filter, &mut deleted),
        Selection::Segment(key) => remove_one(keyspaces, *key, &mut deleted),
    };
    open.remove_all(deleted.segments.iter().copied());
    match result {
        Ok(()) => Ok(deleted),
        Err(source) => Err(DeleteFailed {
            deleted: Box::new(deleted),
            source,
        }),
    }
}

fn remove_matching(
    keyspaces: &Keyspaces,
    open: &OpenSegments,
    filter: &SegmentFilter,
    deleted: &mut Deleted,
) -> Result<(), StoreError> {
    let Selected {
        segments,
        orphans,
        undecided,
    } = View::new(keyspaces, open).selected_by(filter)?;
    for chunk in segments.chunks(SEGMENTS_PER_COMMIT) {
        remove_segment_chunk(keyspaces, chunk, deleted)?;
    }
    for chunk in orphans.chunks(ORPHANS_PER_COMMIT) {
        remove_orphan_chunk(keyspaces, chunk, deleted)?;
    }
    if !undecided.is_empty() {
        warn!(
            count = undecided.len(),
            "a deletion left damaged desktop capture segments or records in the store, because \
             their damage hides whether the deletion's filter selects them"
        );
    }
    deleted.undecided = undecided;
    Ok(())
}

/// Removes `chunk` of segments in one transaction, falling back to per-segment retries on
/// conflict.
fn remove_segment_chunk(
    keyspaces: &Keyspaces,
    chunk: &[SegmentKey],
    deleted: &mut Deleted,
) -> Result<(), StoreError> {
    let reader = keyspaces.read();
    let mut writer = keyspaces.write()?;
    let mut batch_removed = Vec::with_capacity(chunk.len());
    for &key in chunk {
        if let Removal::Removed { .. } = writer.remove_segment_if_present(&reader, key)? {
            batch_removed.push(key);
        }
    }
    drop(reader);
    if batch_removed.is_empty() {
        return Ok(());
    }
    writer.owe_rewrite();
    match writer.commit() {
        Ok(()) => {
            deleted.segments.extend(batch_removed);
            Ok(())
        }
        Err(StoreError::Conflict) => {
            for &key in chunk {
                remove_one(keyspaces, key, deleted)?;
            }
            Ok(())
        }
        Err(err) => Err(err),
    }
}

/// Removes `chunk` of orphan records in one transaction, falling back to per-record retries on
/// conflict.
fn remove_orphan_chunk(
    keyspaces: &Keyspaces,
    chunk: &[Uuid],
    deleted: &mut Deleted,
) -> Result<(), StoreError> {
    let reader = keyspaces.read();
    let mut writer = keyspaces.write()?;
    let mut batch_removed = Vec::with_capacity(chunk.len());
    for &id in chunk {
        let Some(record) = reader.raw_record(id)? else {
            continue;
        };
        if !writer.has_record(id)? {
            continue;
        }
        writer.remove_record(&record);
        batch_removed.push(id);
    }
    drop(reader);
    if batch_removed.is_empty() {
        return Ok(());
    }
    writer.owe_rewrite();
    match writer.commit() {
        Ok(()) => {
            deleted.orphans.extend(batch_removed);
            Ok(())
        }
        Err(StoreError::Conflict) => {
            for &id in chunk {
                if let Removal::Removed { .. } = remove_record(keyspaces, id)? {
                    deleted.orphans.push(id);
                }
            }
            Ok(())
        }
        Err(err) => Err(err),
    }
}

fn remove_one(
    keyspaces: &Keyspaces,
    key: SegmentKey,
    deleted: &mut Deleted,
) -> Result<(), StoreError> {
    if let Removal::Removed { .. } = remove_segment(keyspaces, key)? {
        deleted.segments.push(key);
    }
    Ok(())
}

/// Removes one segment, trying again when a concurrent write conflicts with the removal.
#[expect(
    clippy::significant_drop_tightening,
    reason = "false positive: the commit consumes the transaction"
)]
fn remove_segment(keyspaces: &Keyspaces, segment: SegmentKey) -> Result<Removal, StoreError> {
    retry_on_conflict(|| {
        let reader = keyspaces.read();
        let mut writer = keyspaces.write()?;
        let removal = writer.remove_segment_if_present(&reader, segment)?;
        drop(reader);
        if let Removal::Removed { .. } = removal {
            writer.owe_rewrite();
            writer.commit()?;
        }
        Ok(removal)
    })
}

/// Removes one record that no segment lists, trying again when a concurrent write conflicts
/// with the removal.
#[expect(
    clippy::significant_drop_tightening,
    reason = "false positive: the commit consumes the transaction"
)]
fn remove_record(keyspaces: &Keyspaces, id: Uuid) -> Result<Removal, StoreError> {
    retry_on_conflict(|| {
        let Some(record) = keyspaces.read().raw_record(id)? else {
            return Ok(Removal::AlreadyGone);
        };
        let mut writer = keyspaces.write()?;
        // The check makes the commit conflict with another transaction that removes the record.
        if !writer.has_record(id)? {
            return Ok(Removal::AlreadyGone);
        }
        writer.remove_record(&record);
        writer.owe_rewrite();
        let freed = writer.freed();
        writer.commit()?;
        Ok(Removal::Removed { freed })
    })
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use rstest::rstest;
    use tempfile::TempDir;

    use super::*;
    use crate::desktop_capture::store::SegmentKind;
    use crate::desktop_capture::store::schema::{SegmentStart, StoredBody, Timestamp};
    use crate::desktop_capture::testing::records::everything;
    use crate::desktop_capture::testing::{HOST, dir};

    fn write_ended_segment(keyspaces: &Keyspaces) -> SegmentKey {
        let start = SegmentStart {
            kind: SegmentKind::Active,
            app: "gedit".to_owned(),
            title: "delete-test".to_owned(),
            url: None,
        };
        let mut writer = keyspaces.write().expect("write");
        let seg = writer.start_segment(SystemTime::now().into(), &start).expect("start");
        writer.append(seg, SystemTime::now().into(), StoredBody::SegmentEnded).expect("end");
        writer.commit().expect("commit");
        seg
    }

    fn write_orphans(keyspaces: &Keyspaces, count: usize) -> Vec<Uuid> {
        (0..count)
            .map(|_| {
                let id = keyspaces.next_id_at(Timestamp::from(SystemTime::now()));
                keyspaces.put_raw_record(id, b"corrupt orphan");
                id
            })
            .collect()
    }

    /// A conflict on a segment chunk commit falls back to per-segment retries without
    /// double-counting either earlier chunks or a segment that the conflicting transaction
    /// already removed.
    #[rstest]
    #[case::first_chunk(5, 1, 2)]
    #[case::second_chunk(SEGMENTS_PER_COMMIT + 5, 2, SEGMENTS_PER_COMMIT + 2)]
    fn remove_segment_chunk_falls_back_on_conflict_without_double_counting(
        dir: TempDir,
        #[case] total: usize,
        #[case] conflict_commit: usize,
        #[case] concurrent_index: usize,
    ) {
        let keyspaces = Keyspaces::open(dir.path(), HOST).expect("open");
        let open = OpenSegments::default();
        let segs: Vec<SegmentKey> = (0..total).map(|_| write_ended_segment(&keyspaces)).collect();
        let concurrently_removed = segs[concurrent_index];

        let mut commits = 0_usize;
        keyspaces.on_commit(move |ks| {
            commits += 1;
            if commits == conflict_commit {
                let reader = ks.read();
                let mut writer = ks.write().expect("concurrent write");
                let removal = writer
                    .remove_segment_if_present(&reader, concurrently_removed)
                    .expect("remove segment");
                assert!(matches!(removal, Removal::Removed { .. }));
                drop(reader);
                writer.commit().expect("concurrent commit");
            }
        });

        let deleted =
            delete(&keyspaces, &open, &Selection::Filter(everything())).expect("delete succeeds");
        keyspaces.clear_commit_hook();

        let expected: Vec<SegmentKey> =
            segs.into_iter().filter(|&key| key != concurrently_removed).collect();
        assert_eq!(deleted.segments, expected);
        assert!(deleted.orphans.is_empty());
        assert!(deleted.undecided.is_empty());
        assert!(keyspaces.is_empty());
        assert_eq!(keyspaces.segment_count(), 0);
        assert!(keyspaces.read().owes_rewrite().expect("owes_rewrite"));
    }

    /// A conflict on an orphan chunk commit falls back to per-record retries without
    /// double-counting either earlier chunks or an orphan that the conflicting transaction
    /// already removed.
    #[rstest]
    #[case::first_chunk(5, 1, 2)]
    #[case::second_chunk(ORPHANS_PER_COMMIT + 5, 2, ORPHANS_PER_COMMIT + 2)]
    fn remove_orphan_chunk_falls_back_on_conflict_without_double_counting(
        dir: TempDir,
        #[case] total: usize,
        #[case] conflict_commit: usize,
        #[case] concurrent_index: usize,
    ) {
        let keyspaces = Keyspaces::open(dir.path(), HOST).expect("open");
        let open = OpenSegments::default();
        let orphans = write_orphans(&keyspaces, total);
        let concurrently_removed = orphans[concurrent_index];

        let mut commits = 0_usize;
        keyspaces.on_commit(move |ks| {
            commits += 1;
            if commits == conflict_commit {
                let raw = ks
                    .read()
                    .raw_record(concurrently_removed)
                    .expect("read")
                    .expect("orphan exists");
                let mut writer = ks.write().expect("concurrent write");
                writer.remove_record(&raw);
                writer.commit().expect("concurrent commit");
            }
        });

        let deleted =
            delete(&keyspaces, &open, &Selection::Filter(everything())).expect("delete succeeds");
        keyspaces.clear_commit_hook();

        let expected: Vec<Uuid> =
            orphans.into_iter().filter(|&id| id != concurrently_removed).collect();
        assert_eq!(deleted.orphans, expected);
        assert!(deleted.segments.is_empty());
        assert!(deleted.undecided.is_empty());
        assert!(keyspaces.is_empty());
        assert!(keyspaces.read().owes_rewrite().expect("owes_rewrite"));
    }

    /// Bulk filter deletion removes more than `ORPHANS_PER_COMMIT` orphan records across multiple
    /// transactions.
    #[rstest]
    fn bulk_delete_removes_more_than_orphans_per_commit(dir: TempDir) {
        let keyspaces = Keyspaces::open(dir.path(), HOST).expect("open");
        let open = OpenSegments::default();
        let orphans = write_orphans(&keyspaces, ORPHANS_PER_COMMIT + 50);

        let deleted =
            delete(&keyspaces, &open, &Selection::Filter(everything())).expect("delete succeeds");

        assert_eq!(deleted.orphans, orphans);
        assert!(deleted.segments.is_empty());
        assert!(deleted.undecided.is_empty());
        assert!(keyspaces.is_empty());
        assert!(keyspaces.read().owes_rewrite().expect("owes_rewrite"));
    }
}
