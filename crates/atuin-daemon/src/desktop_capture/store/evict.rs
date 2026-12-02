//! Deletes the oldest segments to bring the store under its size limit.

use std::ops::Bound;
use std::time::{Duration, Instant};

use fjall::Slice;
use parking_lot::Mutex;
use tracing::warn;

use super::keyspaces::{Keyspaces, Reader, RecordEntry, Removal, SegmentEntry, Writer};
use super::model::{Evicted, SegmentKey, StoreError};
use super::schema::{self, BodyKind};

/// The most removals that one transaction of an eviction commits.
const REMOVALS_PER_COMMIT: usize = 64;

/// How long [`Evictor`] waits after a completed full scan of `records` before scanning again for
/// orphan damaged records when no ended segments remain.
const DAMAGE_SCAN_COOLDOWN: Duration = Duration::from_hours(1);

/// Where the next segment walk starts.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum ScanFrom {
    #[default]
    Start,
    At(SegmentKey),
    End,
}

/// Evicts the oldest segments, and skips the scan when nothing new can be evicted.
#[derive(Debug, Default)]
pub struct Evictor {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    /// The keyspaces' evictable generation when a walk of the segments last reached the end of the
    /// store without removing a segment.
    fruitless_at: Option<u64>,
    /// Where the next eviction starts its walk of the segments.
    ///
    /// Every segment before this key is gone, so the walk doesn't step over removed tombstones.
    /// New segments get later keys, so no new segment appears before this key.
    resume_from: ScanFrom,
    damage: DamageScanState,
}

/// Where the scans of `records` for damage stand.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
enum DamageScanState {
    /// A scan from the start of `records` is due.
    #[default]
    Due,
    /// A scan that a conflict interrupted is due to resume after this key.
    Resume(Slice),
    /// The last scan finished at this instant, and the next one is due after
    /// [`DAMAGE_SCAN_COOLDOWN`].
    Finished(Instant),
}

impl DamageScanState {
    fn is_due(&self, now: Instant) -> bool {
        match self {
            Self::Due | Self::Resume(_) => true,
            Self::Finished(at) => now.duration_since(*at) >= DAMAGE_SCAN_COOLDOWN,
        }
    }

    /// The key after which the scan starts.
    fn into_cursor(self) -> Option<Slice> {
        match self {
            Self::Resume(key) => Some(key),
            Self::Due | Self::Finished(_) => None,
        }
    }
}

/// What one scan of the segments removed.
struct Scan {
    evicted: Evicted,
    /// Whether the scan reached the end of the store.
    exhausted: bool,
    /// Where the next scan starts.
    resume_from: ScanFrom,
}

/// What one pass of [`remove_damaged_records`] removed.
struct DamageScan {
    freed: u64,
    next: DamageScanState,
}

/// Inputs snapshotted from [`State`] before running an eviction pass.
struct EvictPlan {
    resume_from: ScanFrom,
    /// The damage scan to run if the walk of the segments doesn't find anything to remove, or
    /// `None` when no damage scan is due.
    damage: Option<DamageScanState>,
}

impl Evictor {
    /// Deletes the oldest ended segments until they add up to at least `bytes` or until none is
    /// left.
    ///
    /// A segment without an end is kept, because a helper run or the sweep of open segments
    /// may still write to it. A removal that conflicts with a concurrent deletion ends the
    /// eviction early, preserving the progress of earlier committed batches so that the next
    /// eviction carries on. A segment whose records are damaged is removed whole. When an
    /// eviction doesn't find any ended segments left, it scans `records` for malformed keys and
    /// records that don't decode, subject to a cooldown.
    pub fn evict(&self, keyspaces: &Keyspaces, bytes: u64) -> Result<Evicted, StoreError> {
        self.evict_at(keyspaces, bytes, Instant::now())
    }

    fn evict_at(
        &self,
        keyspaces: &Keyspaces,
        bytes: u64,
        now: Instant,
    ) -> Result<Evicted, StoreError> {
        if bytes == 0 {
            return Ok(Evicted::default());
        }
        // Only a commit that ends a segment gives segment eviction something new to remove. An
        // eviction that found nothing therefore skips the walk until the next ended segment, or
        // until a damage scan is due. The generation is read before the walk, so that a commit
        // during the walk makes the next eviction walk again.
        let generation = keyspaces.evictable_generation();
        let plan = {
            let state = self.state.lock();
            let damage_due = state.damage.is_due(now);
            if state.fruitless_at == Some(generation) && !damage_due {
                return Ok(Evicted::default());
            }
            EvictPlan {
                resume_from: state.resume_from,
                damage: damage_due.then(|| state.damage.clone()),
            }
        };
        let mut scan = scan(keyspaces, plan.resume_from, bytes)?;
        let fruitless = scan.exhausted && scan.evicted.segments.is_empty();
        let damage = match plan.damage {
            Some(damage) if fruitless && scan.evicted.freed < bytes => {
                let result = remove_damaged_records(keyspaces, damage.into_cursor(), now)?;
                scan.evicted.freed += result.freed;
                Some(result.next)
            }
            _ => None,
        };
        let mut state = self.state.lock();
        state.resume_from = scan.resume_from;
        state.fruitless_at = fruitless.then_some(generation);
        if let Some(damage) = damage {
            state.damage = damage;
        }
        drop(state);
        Ok(scan.evicted)
    }
}

/// The removals of one transaction of an eviction.
struct Batch<'a> {
    writer: Writer<'a>,
    segments: Vec<SegmentKey>,
    removals: usize,
}

impl<'a> Batch<'a> {
    fn new(keyspaces: &'a Keyspaces) -> Result<Self, StoreError> {
        Ok(Self {
            writer: keyspaces.write()?,
            segments: Vec::new(),
            removals: 0,
        })
    }

    /// Commits the batch, and adds what it removed to `evicted`.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "false positive: the commit consumes the transaction"
    )]
    fn commit(self, evicted: &mut Evicted) -> Result<(), StoreError> {
        let mut writer = self.writer;
        let freed = writer.freed();
        if freed > 0 {
            writer.add_evicted(freed)?;
        }
        writer.commit()?;
        evicted.freed += freed;
        evicted.segments.extend(self.segments);
        Ok(())
    }
}

/// Returns the active batch, opening a fresh write transaction only when a removal actually occurs.
fn open_batch<'a, 'b>(
    batch: &'b mut Option<Batch<'a>>,
    keyspaces: &'a Keyspaces,
) -> Result<&'b mut Batch<'a>, StoreError> {
    match batch {
        Some(batch) => Ok(batch),
        None => Ok(batch.insert(Batch::new(keyspaces)?)),
    }
}

/// Walks the segments from `from` on, oldest first, and removes the ended ones until they free
/// `bytes`.
#[expect(
    clippy::significant_drop_tightening,
    reason = "false positive: the iterator borrows the reader until the scan ends"
)]
fn scan(keyspaces: &Keyspaces, from: ScanFrom, bytes: u64) -> Result<Scan, StoreError> {
    let start_key = match from {
        ScanFrom::Start => None,
        ScanFrom::At(key) => Some(key),
        ScanFrom::End => {
            return Ok(Scan {
                evicted: Evicted::default(),
                exhausted: true,
                resume_from: ScanFrom::End,
            });
        }
    };
    let reader = keyspaces.read();
    let mut evicted = Evicted::default();
    let mut batch: Option<Batch<'_>> = None;
    let mut first_kept: Option<SegmentKey> = None;
    // Where the next scan starts if a batch conflicts. Segments of the conflicting batch may come
    // before `first_kept`, so this resume point only advances when a batch commits.
    let mut committed_resume = from;
    let mut next = from;
    let mut exhausted = true;
    for entry in reader.segment_entries_from(start_key) {
        let pending_freed = batch.as_ref().map_or(0, |b| b.writer.freed());
        if evicted.freed + pending_freed >= bytes {
            exhausted = false;
            break;
        }
        match entry? {
            SegmentEntry::Malformed(key) => {
                warn!(?key, "evicting a malformed desktop capture segment key");
                let active = open_batch(&mut batch, keyspaces)?;
                active.writer.remove_malformed_segment_key(key);
                active.removals += 1;
            }
            SegmentEntry::Segment(segment) => {
                next = schema::segment_after(segment).map_or(ScanFrom::End, ScanFrom::At);
                if !is_ended(&reader, segment)? {
                    first_kept.get_or_insert(segment);
                    continue;
                }
                let active = open_batch(&mut batch, keyspaces)?;
                if let Removal::Removed { .. } =
                    active.writer.remove_segment_if_present(&reader, segment)?
                {
                    active.segments.push(segment);
                    active.removals += 1;
                }
            }
        }
        if batch.as_ref().is_some_and(|b| b.removals >= REMOVALS_PER_COMMIT) {
            // Commit this batch before opening the next transaction so that `meta/evicted` updates
            // from this batch are visible to the next batch's snapshot.
            let full = batch.take().expect("checked above");
            match full.commit(&mut evicted) {
                Ok(()) => committed_resume = first_kept.map_or(next, ScanFrom::At),
                Err(StoreError::Conflict) => return Ok(ended_early(evicted, committed_resume)),
                Err(err) => return Err(err),
            }
        }
    }
    if let Some(remaining) = batch {
        match remaining.commit(&mut evicted) {
            Ok(()) => {}
            Err(StoreError::Conflict) => return Ok(ended_early(evicted, committed_resume)),
            Err(err) => return Err(err),
        }
    }
    Ok(Scan {
        evicted,
        exhausted,
        resume_from: first_kept.map_or(next, ScanFrom::At),
    })
}

/// A scan that a conflicting deletion ended.
///
/// The next scan resumes after the last committed batch, or at the first open segment if one
/// preceded that batch.
fn ended_early(evicted: Evicted, resume_from: ScanFrom) -> Scan {
    Scan {
        evicted,
        exhausted: false,
        resume_from,
    }
}

/// Commits one batch of damaged-record removals, updating `meta/evicted`.
fn commit_damage_batch(mut writer: Writer<'_>) -> Result<u64, StoreError> {
    let freed = writer.freed();
    if freed > 0 {
        writer.add_evicted(freed)?;
    }
    writer.commit()?;
    Ok(freed)
}

/// Removes malformed record keys and records that don't decode, starting after `cursor`.
///
/// A conflict with a concurrent deletion stops the scan, and the next scan resumes after the last
/// committed batch.
#[expect(
    clippy::significant_drop_tightening,
    reason = "false positive: commit consumes the write transaction"
)]
fn remove_damaged_records(
    keyspaces: &Keyspaces,
    cursor: Option<Slice>,
    now: Instant,
) -> Result<DamageScan, StoreError> {
    let reader = keyspaces.read();
    let start = cursor.as_ref().map_or(Bound::Unbounded, |key| Bound::Excluded(key.clone()));
    let mut writer: Option<Writer<'_>> = None;
    let mut removals = 0_usize;
    let mut freed = 0_u64;
    let mut committed_cursor = cursor;

    for entry in reader.record_entries_from_bound(start) {
        let last_seen = match entry? {
            RecordEntry::Malformed { key, value_len } => {
                let active = match &mut writer {
                    Some(w) => w,
                    None => writer.insert(keyspaces.write()?),
                };
                if active.has_raw_record(&key)? {
                    warn!(?key, "evicting a malformed desktop capture record key");
                    active.remove_raw_record_key(key.clone(), value_len);
                    removals += 1;
                }
                key
            }
            RecordEntry::Record(raw) => {
                let key = Slice::from(*raw.id.as_bytes());
                if let Err(err) = raw.head() {
                    if !err.is_damage() {
                        return Err(err);
                    }
                    let active = match &mut writer {
                        Some(w) => w,
                        None => writer.insert(keyspaces.write()?),
                    };
                    // The reader's snapshot can still hold a record that a deletion has removed
                    // since.
                    if active.has_record(raw.id)? {
                        warn!(%err, record = %raw.id, "evicting a damaged desktop capture record");
                        active.remove_record(&raw);
                        removals += 1;
                    }
                }
                key
            }
        };
        if removals >= REMOVALS_PER_COMMIT {
            let full = writer.take().expect("removals > 0 implies writer is Some");
            match commit_damage_batch(full) {
                Ok(batch_freed) => {
                    freed += batch_freed;
                    committed_cursor = Some(last_seen);
                    removals = 0;
                }
                Err(StoreError::Conflict) => {
                    return Ok(DamageScan {
                        freed,
                        next: interrupted(committed_cursor),
                    });
                }
                Err(err) => return Err(err),
            }
        }
    }
    drop(reader);
    if let Some(remaining) = writer {
        match commit_damage_batch(remaining) {
            Ok(batch_freed) => freed += batch_freed,
            Err(StoreError::Conflict) => {
                return Ok(DamageScan {
                    freed,
                    next: interrupted(committed_cursor),
                });
            }
            Err(err) => return Err(err),
        }
    }
    Ok(DamageScan {
        freed,
        next: DamageScanState::Finished(now),
    })
}

/// The state of a damage scan that a conflict interrupted after the scan committed through
/// `cursor`.
fn interrupted(cursor: Option<Slice>) -> DamageScanState {
    cursor.map_or(DamageScanState::Due, DamageScanState::Resume)
}

/// Whether a segment has ended. A segment whose records are all damaged counts as ended, so
/// that an eviction removes it.
fn is_ended(reader: &Reader<'_>, segment: SegmentKey) -> Result<bool, StoreError> {
    let last = reader.last_intact_head(segment)?;
    Ok(last.is_none_or(|last| last.head.body == BodyKind::SegmentEnded))
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use rstest::rstest;
    use tempfile::TempDir;
    use uuid::Uuid;

    use super::*;
    use crate::desktop_capture::store::SegmentKind;
    use crate::desktop_capture::store::schema::{SegmentStart, StoredBody, Timestamp};
    use crate::desktop_capture::testing::{HOST, dir};

    fn start_record() -> SegmentStart {
        SegmentStart {
            kind: SegmentKind::Active,
            app: "gedit".to_owned(),
            title: "open".to_owned(),
            url: None,
        }
    }

    #[derive(Clone, Copy)]
    enum SegmentState {
        Open,
        Ended,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum LeadingOpen {
        Absent,
        Present,
    }

    fn write_segment(keyspaces: &Keyspaces, state: SegmentState) -> SegmentKey {
        let mut writer = keyspaces.write().expect("write");
        let seg = writer.start_segment(SystemTime::now().into(), &start_record()).expect("start");
        if matches!(state, SegmentState::Ended) {
            writer.append(seg, SystemTime::now().into(), StoredBody::SegmentEnded).expect("end");
        }
        writer.commit().expect("commit");
        seg
    }

    fn end_segment(keyspaces: &Keyspaces, segment: SegmentKey) {
        let mut writer = keyspaces.write().expect("write");
        writer.append(segment, SystemTime::now().into(), StoredBody::SegmentEnded).expect("end");
        writer.commit().expect("commit");
    }

    fn remove_segment_concurrently(keyspaces: &Keyspaces, segment: SegmentKey) {
        let reader = keyspaces.read();
        let mut writer = keyspaces.write().expect("concurrent write");
        let removal = writer.remove_segment_if_present(&reader, segment).expect("remove segment");
        assert!(matches!(removal, Removal::Removed { .. }));
        drop(reader);
        writer.commit().expect("concurrent commit");
    }

    #[rstest]
    fn damage_scan_cooldown_skips_repeat_scans_until_cooldown_elapses(dir: TempDir) {
        let keyspaces = Keyspaces::open(dir.path(), HOST).expect("open");
        let evictor = Evictor::default();

        // Keep an open segment so the store stays non-empty.
        let _ = write_segment(&keyspaces, SegmentState::Open);

        let t0 = Instant::now();
        // First scan doesn't find any ended segments and runs the damage scan once.
        let first = evictor.evict_at(&keyspaces, u64::MAX, t0).expect("first evict");
        assert_eq!(first, Evicted::default());

        // Inject a malformed key and bump evictable generation by ending a segment.
        keyspaces.put_raw_record_key(b"bad", b"corrupt");
        let seg = write_segment(&keyspaces, SegmentState::Ended);

        // Evicting the ended segment leaves the malformed record untouched because ended segments
        // were evicted in this pass.
        let second =
            evictor.evict_at(&keyspaces, u64::MAX, t0 + Duration::from_secs(60)).expect("second");
        assert_eq!(second.segments, [seg]);

        // Within the cooldown, an empty scan skips `remove_damaged_records`.
        let third =
            evictor.evict_at(&keyspaces, u64::MAX, t0 + Duration::from_secs(120)).expect("third");
        assert_eq!(third, Evicted::default());

        // Once the cooldown elapses, the damage scan removes the malformed record key even without
        // another segment ending.
        let fourth = evictor
            .evict_at(&keyspaces, u64::MAX, t0 + DAMAGE_SCAN_COOLDOWN)
            .expect("damage scan after cooldown");
        assert!(fourth.segments.is_empty());
        assert!(fourth.freed > 0, "malformed record key should be evicted after cooldown");
    }

    /// Once `DAMAGE_SCAN_COOLDOWN` elapses, a fruitless generation still runs a damage scan even
    /// when no segments have ended since the last scan.
    #[rstest]
    fn post_cooldown_damage_scan_runs_without_new_ended_segments(dir: TempDir) {
        let keyspaces = Keyspaces::open(dir.path(), HOST).expect("open");
        let evictor = Evictor::default();
        let _ = write_segment(&keyspaces, SegmentState::Open);

        let mut now = Instant::now();
        assert_eq!(
            evictor.evict_at(&keyspaces, u64::MAX, now).expect("initial"),
            Evicted::default()
        );
        let initial_generation = keyspaces.evictable_generation();

        for round in 0_u8..2 {
            keyspaces.put_raw_record_key(&[b'x', round], b"corrupt");

            // Before the cooldown elapses, `fruitless_at` skips the scan.
            let skipped = evictor
                .evict_at(&keyspaces, u64::MAX, now + DAMAGE_SCAN_COOLDOWN - Duration::from_secs(1))
                .expect("within cooldown");
            assert_eq!(skipped, Evicted::default(), "round {round}");

            // Once the cooldown elapses, the damage scan runs with the same evictable generation.
            now += DAMAGE_SCAN_COOLDOWN;
            assert_eq!(keyspaces.evictable_generation(), initial_generation);
            let scanned = evictor.evict_at(&keyspaces, u64::MAX, now).expect("post-cooldown");
            assert!(scanned.segments.is_empty(), "round {round}");
            assert!(scanned.freed > 0, "round {round}: damaged key must be evicted");

            let repeat = evictor
                .evict_at(&keyspaces, u64::MAX, now + Duration::from_secs(1))
                .expect("repeat");
            assert_eq!(repeat, Evicted::default(), "round {round}");
        }
    }

    /// A multi-batch damage scan that conflicts mid-way resumes after its last committed batch.
    ///
    /// Even when a retry conflicts before freeing any bytes, the scan stays due, so that the next
    /// call finishes the remaining damaged records without any new segment ending.
    #[rstest]
    fn interrupted_multi_batch_damage_scan_resumes_via_cursor(dir: TempDir) {
        let keyspaces = Keyspaces::open(dir.path(), HOST).expect("open");
        let evictor = Evictor::default();
        let open_seg = write_segment(&keyspaces, SegmentState::Open);

        let total_damaged = REMOVALS_PER_COMMIT + 20;
        let damaged: Vec<Uuid> = (0..total_damaged)
            .map(|_| {
                let id = keyspaces.next_id_at(Timestamp::from(SystemTime::now()));
                keyspaces.put_raw_record(id, b"not a valid record");
                id
            })
            .collect();

        let conflict_a = damaged[REMOVALS_PER_COMMIT];
        let conflict_b = damaged[REMOVALS_PER_COMMIT + 1];
        let mut commits = 0_usize;
        keyspaces.on_commit(move |ks| {
            commits += 1;
            let target = match commits {
                2 => conflict_a,
                3 => conflict_b,
                _ => return,
            };
            let raw = ks.read().raw_record(target).expect("read").expect("target exists");
            let mut writer = ks.write().expect("concurrent write");
            writer.remove_record(&raw);
            writer.commit().expect("concurrent commit");
        });

        let t0 = Instant::now();
        // Batch 1 removes `REMOVALS_PER_COMMIT` records; Batch 2 conflicts on `conflict_a`.
        let first = evictor.evict_at(&keyspaces, u64::MAX, t0).expect("first evict");
        assert!(first.segments.is_empty());
        assert!(first.freed > 0);
        let resume =
            DamageScanState::Resume(Slice::from(*damaged[REMOVALS_PER_COMMIT - 1].as_bytes()));
        assert_eq!(evictor.state.lock().damage, resume);

        // First retry immediately conflicts on `conflict_b`, freeing nothing while keeping the
        // scan due, so that the skip of a fruitless generation doesn't suppress the next resume.
        let second = evictor.evict_at(&keyspaces, u64::MAX, t0).expect("second evict");
        assert_eq!(second, Evicted::default());
        assert_eq!(evictor.state.lock().damage, resume);

        // Second retry finishes the remaining damaged records.
        let third = evictor.evict_at(&keyspaces, u64::MAX, t0).expect("third evict");
        assert!(third.segments.is_empty());
        assert!(third.freed > 0);
        assert_eq!(evictor.state.lock().damage, DamageScanState::Finished(t0));

        keyspaces.clear_commit_hook();
        let remaining: Vec<Uuid> =
            keyspaces.read().records().map(|r| r.expect("record").id).collect();
        assert_eq!(remaining, [open_seg.0]);
        assert_eq!(keyspaces.read().evicted().expect("evicted"), first.freed + third.freed);
    }

    /// A conflict on a batch that holds an ended segment before an open one resumes the next scan
    /// at the ended segment, so that the next eviction removes it.
    #[rstest]
    fn conflict_resumes_before_ended_segments_of_the_failed_batch(dir: TempDir) {
        let keyspaces = Keyspaces::open(dir.path(), HOST).expect("open");
        let evictor = Evictor::default();
        let ended_first = write_segment(&keyspaces, SegmentState::Ended);
        let open = write_segment(&keyspaces, SegmentState::Open);
        let ended_last = write_segment(&keyspaces, SegmentState::Ended);
        keyspaces.on_commit(move |ks| remove_segment_concurrently(ks, ended_last));

        let t0 = Instant::now();
        let first = evictor.evict_at(&keyspaces, u64::MAX, t0).expect("first evict");
        assert_eq!(first, Evicted::default());
        assert_eq!(evictor.state.lock().resume_from, ScanFrom::Start);

        keyspaces.clear_commit_hook();
        let second =
            evictor.evict_at(&keyspaces, u64::MAX, t0 + Duration::from_secs(1)).expect("retry");
        assert_eq!(second.segments, [ended_first]);
        assert_eq!(evictor.state.lock().resume_from, ScanFrom::At(open));
    }

    /// A mid-scan conflict during multi-batch segment eviction preserves Batch 1's progress and
    /// resumes at `first_kept` when an open segment preceded Batch 1, or after Batch 1 otherwise.
    #[rstest]
    #[case::no_open_tail_conflict(LeadingOpen::Absent, REMOVALS_PER_COMMIT + 10)]
    #[case::no_open_full_batch_conflict(LeadingOpen::Absent, 2 * REMOVALS_PER_COMMIT + 5)]
    #[case::with_open_tail_conflict(LeadingOpen::Present, REMOVALS_PER_COMMIT + 10)]
    #[case::with_open_full_batch_conflict(LeadingOpen::Present, 2 * REMOVALS_PER_COMMIT + 5)]
    fn multi_batch_segment_eviction_conflict_resumes_from_expected_cursor(
        dir: TempDir,
        #[case] leading_open: LeadingOpen,
        #[case] total_ended: usize,
    ) {
        let keyspaces = Keyspaces::open(dir.path(), HOST).expect("open");
        let evictor = Evictor::default();

        let open_seg = (leading_open == LeadingOpen::Present)
            .then(|| write_segment(&keyspaces, SegmentState::Open));
        let ended_segs: Vec<SegmentKey> =
            (0..total_ended).map(|_| write_segment(&keyspaces, SegmentState::Ended)).collect();

        let conflicting = ended_segs[REMOVALS_PER_COMMIT];
        let mut commits = 0_usize;
        keyspaces.on_commit(move |ks| {
            commits += 1;
            if commits == 2 {
                remove_segment_concurrently(ks, conflicting);
            }
        });

        let t0 = Instant::now();
        let first = evictor.evict_at(&keyspaces, u64::MAX, t0).expect("first evict");
        assert_eq!(first.segments, ended_segs[..REMOVALS_PER_COMMIT]);
        assert!(first.freed > 0);
        {
            let state = evictor.state.lock();
            let resume_from = state.resume_from;
            let fruitless = state.fruitless_at;
            drop(state);
            let expected_resume = match open_seg {
                Some(open) => ScanFrom::At(open),
                None => ScanFrom::At(
                    schema::segment_after(ended_segs[REMOVALS_PER_COMMIT - 1]).expect("next key"),
                ),
            };
            assert_eq!(resume_from, expected_resume);
            assert!(fruitless.is_none());
        }

        // The retry round evicts the rest of the ended segments without any new segment ending.
        let second =
            evictor.evict_at(&keyspaces, u64::MAX, t0 + Duration::from_secs(1)).expect("retry");
        assert_eq!(second.segments, ended_segs[REMOVALS_PER_COMMIT + 1..]);

        keyspaces.clear_commit_hook();
        if let Some(open) = open_seg {
            assert_eq!(evictor.state.lock().resume_from, ScanFrom::At(open));
            end_segment(&keyspaces, open);
            let third = evictor
                .evict_at(&keyspaces, u64::MAX, t0 + Duration::from_secs(2))
                .expect("evict ended open segment");
            assert_eq!(third.segments, [open]);
            assert_eq!(
                keyspaces.read().evicted().expect("evicted"),
                first.freed + second.freed + third.freed,
            );
        } else {
            assert_eq!(keyspaces.read().evicted().expect("evicted"), first.freed + second.freed);
        }
        assert!(keyspaces.is_empty());
        assert_eq!(keyspaces.segment_count(), 0);
    }
}
