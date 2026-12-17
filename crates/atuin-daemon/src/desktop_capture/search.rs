//! Search over the contents that the store holds, through the search index.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::SystemTime;

use futures::{StreamExt as _, stream};
use tracing::warn;

use super::index::{DesktopIndex, IndexError, RangeStart, StraddlingSegments};
use super::store::{
    Admission, ContentKey, DesktopStore, Matched, MatchedContent, MatchedRecord, SegmentFilter,
    SegmentKey, StoreError,
};

/// The most candidates that one search takes from the index.
const MAX_CANDIDATES: u32 = 2_000;

/// The fewest candidates that the store judges at once.
const MIN_JUDGED_AT_ONCE: usize = 8;

/// How many contents the search reads from the store at once.
const CONCURRENT_READS: usize = 8;

/// A failure while searching desktop capture contents across the index and store.
#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Index(#[from] IndexError),
}

/// The contents that match `query` and `filter` and that the store still holds, best first, up
/// to `limit`, each with a snippet of about `snippet_chars` characters around `query`.
///
/// Search removes the index rows of the segments and the contents that the store no longer
/// holds.
pub async fn search(
    store: &DesktopStore,
    index: &DesktopIndex,
    query: &str,
    filter: SegmentFilter,
    limit: u32,
    snippet_chars: usize,
) -> Result<Vec<MatchedContent>, SearchError> {
    if limit == 0 || filter.matches_nothing() {
        return Ok(Vec::new());
    }
    let search = Search {
        store,
        index,
        query: Arc::from(query),
        filter: Arc::new(filter),
        limit,
        snippet_chars,
        verdicts: HashMap::new(),
        read: HashMap::new(),
        straddling: None,
    };
    search.run().await
}

/// One search, which takes more candidates from the index in each round until it has enough
/// hits.
struct Search<'a> {
    store: &'a DesktopStore,
    index: &'a DesktopIndex,
    query: Arc<str>,
    filter: Arc<SegmentFilter>,
    limit: u32,
    snippet_chars: usize,
    /// What the store said of each candidate that the search has judged, which later rounds
    /// reuse.
    verdicts: HashMap<ContentKey, Verdict>,
    /// The contents that earlier rounds read.
    read: HashMap<ContentKey, MatchedContent>,
    /// The segments that started before the filter's range and overlap it, once the search has
    /// listed them for the index to apply the whole range.
    straddling: Option<StraddlingSegments>,
}

/// What a search found of one candidate.
#[derive(Debug, Clone)]
enum Verdict {
    Judged(Matched),
    /// The store could not judge the candidate, or admitted the candidate and then could not
    /// read its content.
    Unreadable,
}

/// A candidate that the store admitted.
struct Admitted {
    key: ContentKey,
    found: MatchedRecord,
}

/// The candidates of one round of a search that the store admits, and the rows of the index
/// that are stale.
struct Found {
    admitted: Vec<Admitted>,
    /// The segments that the store no longer holds.
    stale_segments: Vec<SegmentKey>,
    /// The contents that no record of their segment observed.
    stale_contents: Vec<ContentKey>,
    /// Whether the search took every candidate that the index holds.
    exhausted: bool,
}

impl Found {
    const fn has_stale(&self) -> bool {
        !self.stale_segments.is_empty() || !self.stale_contents.is_empty()
    }

    async fn remove_stale(&self, index: &DesktopIndex) -> Result<(), IndexError> {
        index.remove(&self.stale_segments).await?;
        index.remove_contents(&self.stale_contents).await
    }
}

/// The contents of a round's admitted candidates.
struct Contents {
    /// The contents that the store read, in the order of the candidates.
    hits: Vec<MatchedContent>,
    /// The candidates whose content the store could not read.
    unreadable: Vec<ContentKey>,
}

impl Search<'_> {
    async fn run(mut self) -> Result<Vec<MatchedContent>, SearchError> {
        let mut candidates = self.limit;
        loop {
            let found = self.round(candidates).await?;
            // A segment or a content that the store deleted after the index learned of it
            // leaves stale rows, which take the places of other hits. Removing them and
            // searching again fills those places.
            if found.has_stale() {
                match found.remove_stale(self.index).await {
                    Ok(()) => continue,
                    Err(err) => warn!(?err, "could not remove stale desktop capture search hits"),
                }
            }
            // The index cannot apply every part of the filter, so the candidates that the store
            // excludes take the places of other hits. Taking more candidates fills those
            // places.
            let full = found.admitted.len() >= self.limit as usize;
            if !full && !found.exhausted && candidates >= MAX_CANDIDATES && self.can_bound_start() {
                // The segments that ended before the range can take every candidate. With the
                // segments that straddle the range's start listed, the index applies the whole
                // range, so the store admits the index's candidates.
                let straddling = self.store.straddling(Arc::clone(&self.filter)).await?;
                self.straddling = Some(StraddlingSegments::new(straddling));
                candidates = self.limit;
                continue;
            }
            if full || found.exhausted || candidates >= MAX_CANDIDATES {
                let contents = self.contents(found.admitted).await?;
                // A hit whose content the store can't read takes the place of another hit.
                // When the round had enough hits, more candidates may follow, so another round
                // fills that place.
                if contents.unreadable.is_empty() || !full {
                    return Ok(contents.hits);
                }
                let unreadable = contents.unreadable.into_iter();
                self.verdicts.extend(unreadable.map(|key| (key, Verdict::Unreadable)));
                self.read.extend(contents.hits.into_iter().map(|hit| (hit.key, hit)));
                continue;
            }
            candidates = candidates.saturating_mul(4).min(MAX_CANDIDATES);
        }
    }

    /// Whether listing the segments that straddle the start of the filter's range could narrow
    /// the index's candidates. A range that starts at the epoch doesn't leave any segment out.
    fn can_bound_start(&self) -> bool {
        self.straddling.is_none() && self.filter.from > SystemTime::UNIX_EPOCH
    }

    /// Takes the best `candidates` of the index, and judges them in order until the store has
    /// admitted [`Self::limit`] of them.
    ///
    /// The store judges each candidate once per search. When many candidates are rejected by the
    /// store's time filter, the chunk size doubles on each subsequent dispatch so high-rejection
    /// searches finish in O(log(candidates / limit)) round-trips.
    async fn round(&mut self, candidates: u32) -> Result<Found, SearchError> {
        let start = self.straddling.as_ref().map_or(RangeStart::Kept, RangeStart::Straddling);
        let keys = self.index.search(&self.query, &self.filter, start, candidates).await?;
        let mut found = Found {
            admitted: Vec::new(),
            stale_segments: Vec::new(),
            stale_contents: Vec::new(),
            exhausted: keys.len() < candidates as usize,
        };
        let limit = self.limit as usize;
        let mut chunk_size = limit.max(MIN_JUDGED_AT_ONCE);
        let mut index = 0;
        while found.admitted.len() < limit && index < keys.len() {
            // Drain any prefix of keys that earlier rounds already judged without touching the
            // blocking pool.
            while found.admitted.len() < limit && index < keys.len() {
                let key = keys[index];
                let Some(verdict) = self.verdicts.get(&key) else {
                    break;
                };
                record_verdict(key, verdict, &mut found);
                index += 1;
            }
            if found.admitted.len() >= limit || index >= keys.len() {
                break;
            }
            let take = chunk_size.min(keys.len() - index);
            let next = &keys[index..index + take];
            self.judge(next).await?;
            for &key in next {
                if found.admitted.len() >= limit {
                    break;
                }
                record_verdict(key, &self.verdicts[&key], &mut found);
            }
            index += take;
            chunk_size = chunk_size.saturating_mul(2);
        }
        Ok(found)
    }

    /// Has the store judge each of `keys` that the search has not judged yet, in one read of
    /// the store.
    async fn judge(&mut self, keys: &[ContentKey]) -> Result<(), SearchError> {
        let new: Vec<ContentKey> =
            keys.iter().copied().filter(|key| !self.verdicts.contains_key(key)).collect();
        if new.is_empty() {
            return Ok(());
        }
        let judged = self.store.admit_all(new, Arc::clone(&self.filter)).await?;
        for Admission { key, matched } in judged {
            let verdict = matched.map_or_else(
                |err| {
                    warn!(?err, "could not read a desktop capture search hit");
                    Verdict::Unreadable
                },
                Verdict::Judged,
            );
            self.verdicts.insert(key, verdict);
        }
        Ok(())
    }

    /// Reads the contents of the admitted candidates, in order.
    ///
    /// A content that an earlier round read comes from [`Self::read`]. A damaged content is
    /// logged and left out, while whole-store failures propagate immediately.
    async fn contents(&mut self, admitted: Vec<Admitted>) -> Result<Contents, SearchError> {
        let mut contents = Contents {
            hits: Vec::with_capacity(admitted.len()),
            unreadable: Vec::new(),
        };
        let store = self.store;
        let query = Arc::clone(&self.query);
        let snippet_chars = self.snippet_chars;
        let read = &mut self.read;
        let mut reads = stream::iter(admitted)
            .map(|Admitted { key, found }| {
                let earlier = read.remove(&key);
                let query = Arc::clone(&query);
                async move {
                    let content = match earlier {
                        Some(content) => Ok(content),
                        None => store.matched_content(key, found, query, snippet_chars).await,
                    };
                    (key, content)
                }
            })
            .buffered(CONCURRENT_READS);
        while let Some((key, content)) = reads.next().await {
            match content {
                Ok(content) => contents.hits.push(content),
                Err(err @ (StoreError::Closed | StoreError::Reopen(_))) => {
                    return Err(SearchError::Store(err));
                }
                Err(err) => {
                    warn!(?err, "could not read a desktop capture search hit");
                    contents.unreadable.push(key);
                }
            }
        }
        Ok(contents)
    }
}

fn record_verdict(key: ContentKey, verdict: &Verdict, found: &mut Found) {
    match verdict {
        Verdict::Judged(Matched::Found(record)) => found.admitted.push(Admitted {
            key,
            found: record.clone(),
        }),
        Verdict::Judged(Matched::NoSegment) => found.stale_segments.push(key.segment),
        Verdict::Judged(Matched::NoObservation) => found.stale_contents.push(key),
        Verdict::Judged(Matched::Excluded) | Verdict::Unreadable => {}
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use atuin_desktop_capture::ContentHash;
    use rstest::rstest;
    use uuid::Uuid;

    use super::*;
    use crate::desktop_capture::store::{Kinds, SegmentKind};
    use crate::desktop_capture::testing::records::{
        ended, everything, notification, snapshot, started, window, written,
    };
    use crate::desktop_capture::testing::{Opened, indexed_keys, opened};
    use crate::grpc::desktop_capture::SNIPPET_CHARS;

    fn keys(hits: &[MatchedContent]) -> Vec<ContentKey> {
        hits.iter().map(|hit| hit.key).collect()
    }

    fn ago(secs: u64) -> SystemTime {
        SystemTime::now() - Duration::from_secs(secs)
    }

    #[rstest]
    #[tokio::test]
    async fn a_notification_is_found_by_its_body(#[future(awt)] opened: Opened) {
        let Opened {
            dir: _dir,
            store,
            index,
        } = opened;
        let items = written(&store, [notification("disk", ago(5))]).await;
        index.add(items).await.expect("index");
        let filter = SegmentFilter {
            kinds: Kinds::only(SegmentKind::Notification),
            ..everything()
        };

        let hits =
            search(&store, &index, "body disk", filter, 5, SNIPPET_CHARS).await.expect("search");

        let segments = store.segments(everything()).await.expect("segments");
        assert_eq!(segments.len(), 1);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].key.segment, segments[0].key);
        assert_eq!(hits[0].kind, SegmentKind::Notification);
    }

    /// Search removes the rows of a segment that the store deleted, and the row of a content
    /// that its segment never observed, and searches again to fill their places.
    #[rstest]
    #[tokio::test]
    async fn search_removes_the_hits_of_deleted_segments_and_contents(
        #[future(awt)] opened: Opened,
    ) {
        let Opened {
            dir: _dir,
            store,
            index,
        } = opened;
        let items = written(&store, [
            started(1, "gedit", "notes", ago(5)),
            snapshot(1, ago(4), window("quokka")),
        ])
        .await;
        let found = items[0].clone();
        // This row stands for a content that the store lost. For example, a crash can lose a
        // content. Of two rows that rank the same, the newer comes first, so this row ranks
        // first.
        let mut unobserved = found.clone();
        unobserved.key.hash = ContentHash([7; 32]);
        // The deleted segment's row ranks before the lost content's row.
        let mut deleted = found.clone();
        deleted.key.segment = SegmentKey(Uuid::now_v7());
        index.add([found.clone(), unobserved.clone(), deleted]).await.expect("index");

        let hits =
            search(&store, &index, "quokka", everything(), 1, SNIPPET_CHARS).await.expect("search");

        assert_eq!(keys(&hits), [found.key]);
        assert_eq!(indexed_keys(&index, "quokka").await, [found.key]);
    }

    /// The index cannot tell when a segment ended, so search takes more candidates when the
    /// store excludes the ones that ended before the filter's range.
    ///
    /// Each hit is expanded once, however many rounds the search takes.
    #[rstest]
    #[tokio::test]
    async fn search_takes_more_candidates_when_the_store_excludes_some(
        #[future(awt)] opened: Opened,
    ) {
        let Opened {
            dir: _dir,
            store,
            index,
        } = opened;
        // Of rows that rank the same, the newest comes first. The index's first candidate is
        // therefore the second recent segment's row, and the index's last candidate is the
        // first recent segment's row.
        let first = written(&store, [
            started(1, "gedit", "recent", ago(10)),
            snapshot(1, ago(9), window("needle")),
        ])
        .await;
        index.add(first.clone()).await.expect("index");
        for n in 2..30 {
            let old = written(&store, [
                started(n, "gedit", "old", ago(1000)),
                snapshot(n, ago(999), window("needle")),
                ended(n, ago(998)),
            ])
            .await;
            index.add(old).await.expect("index");
        }
        let second = written(&store, [
            started(30, "gedit", "recent", ago(10)),
            snapshot(30, ago(9), window("needle")),
        ])
        .await;
        index.add(second.clone()).await.expect("index");
        let filter = SegmentFilter {
            from: ago(100),
            ..everything()
        };
        let before = store.expansions();

        let hits =
            search(&store, &index, "needle", filter, 2, SNIPPET_CHARS).await.expect("search");

        assert_eq!(keys(&hits), [second[0].key, first[0].key]);
        assert_eq!(store.expansions() - before, 2, "each hit is expanded once");
    }

    /// When more than [`MAX_CANDIDATES`] segments that ended before the filter's range rank
    /// first, search still finds the segments in the range, including one that started before
    /// it.
    #[rstest]
    #[tokio::test]
    async fn search_finds_the_range_behind_the_most_candidates(#[future(awt)] opened: Opened) {
        let Opened {
            dir: _dir,
            store,
            index,
        } = opened;
        // A shorter text ranks first, so the old segments' rows come before the others.
        let old = (10..u64::from(MAX_CANDIDATES) + 20).flat_map(|n| {
            [
                started(n, "gedit", "old", ago(1000)),
                snapshot(n, ago(999), window("needle")),
                ended(n, ago(998)),
            ]
        });
        index.add(written(&store, old).await).await.expect("index");
        let straddling = written(&store, [
            started(1, "gedit", "straddling", ago(1000)),
            snapshot(1, ago(999), window("needle among a few words")),
            ended(1, ago(50)),
        ])
        .await;
        let recent = written(&store, [
            started(2, "gedit", "recent", ago(10)),
            snapshot(2, ago(9), window("needle among many more words than the other one has")),
        ])
        .await;
        index.add(straddling.iter().chain(&recent).cloned()).await.expect("index");
        let filter = SegmentFilter {
            from: ago(100),
            ..everything()
        };

        let hits =
            search(&store, &index, "needle", filter, 5, SNIPPET_CHARS).await.expect("search");

        assert_eq!(keys(&hits), [straddling[0].key, recent[0].key]);
    }

    #[rstest]
    #[tokio::test]
    async fn search_leaves_out_hits_that_do_not_read(#[future(awt)] opened: Opened) {
        let Opened {
            dir: _dir,
            store,
            index,
        } = opened;
        let mut items = written(&store, [
            started(1, "gedit", "notes", ago(5)),
            snapshot(1, ago(4), window("quokka")),
        ])
        .await;
        let mut missing = items[0].clone();
        missing.key.segment = SegmentKey(Uuid::now_v7());
        items.push(missing);
        index.add(items).await.expect("index");

        let hits = search(&store, &index, "quokka", everything(), 20, SNIPPET_CHARS)
            .await
            .expect("search");

        let snippets: Vec<_> = hits.iter().map(|hit| hit.snippet.as_str()).collect();
        assert_eq!(snippets, ["quokka"]);
    }

    /// A hit whose content the store can't read gives its place to the next candidate.
    #[rstest]
    #[case::one(1)]
    #[case::more_than_there_are(5)]
    #[tokio::test]
    async fn search_fills_the_place_of_a_content_that_does_not_read(
        #[future(awt)] opened: Opened,
        #[case] limit: u32,
    ) {
        let Opened {
            dir: _dir,
            store,
            index,
        } = opened;
        let older = written(&store, [
            started(1, "gedit", "older", ago(10)),
            snapshot(1, ago(9), window("quokka")),
        ])
        .await;
        // Of two rows that rank the same, the newer comes first.
        let damaged = written(&store, [
            started(2, "gedit", "damaged", ago(5)),
            snapshot(2, ago(4), window("quokka")),
        ])
        .await;
        index.add(older.iter().chain(&damaged).cloned()).await.expect("index");
        store.put_raw_content(damaged[0].key, b"not a content");

        let hits = search(&store, &index, "quokka", everything(), limit, SNIPPET_CHARS)
            .await
            .expect("search");

        assert_eq!(keys(&hits), [older[0].key]);
    }

    /// A whole-store error such as a closed store propagates instead of turning into empty hits.
    #[rstest]
    #[tokio::test]
    async fn search_propagates_closed_store_error(#[future(awt)] opened: Opened) {
        let Opened {
            dir: _dir,
            store,
            index,
        } = opened;
        let items = written(&store, [
            started(1, "gedit", "notes", ago(5)),
            snapshot(1, ago(4), window("quokka")),
        ])
        .await;
        index.add(items).await.expect("index");
        store.close().await.expect("close");

        let err = search(&store, &index, "quokka", everything(), 5, SNIPPET_CHARS)
            .await
            .expect_err("closed store must propagate");
        assert!(matches!(err, SearchError::Store(StoreError::Closed)), "{err:?}");
    }

    /// A damaged trailing record in a segment does not prevent search from admitting an earlier
    /// intact observation of that segment.
    #[rstest]
    #[tokio::test]
    async fn search_admits_segment_past_a_damaged_trailing_record(#[future(awt)] opened: Opened) {
        let Opened {
            dir: _dir,
            store,
            index,
        } = opened;
        let items = written(&store, [
            started(1, "gedit", "notes", ago(10)),
            snapshot(1, ago(9), window("prefix text platypus suffix text")),
            snapshot(1, ago(8), window("later snapshot")),
        ])
        .await;
        index.add(items.clone()).await.expect("index");
        let segment = items[0].key.segment;
        let listed = store.snapshots(segment.0).await.expect("snapshots").expect("segment");
        store.put_raw_record(listed.snapshots[1].record, b"damaged trailing record");

        let hits = search(&store, &index, "platypus", everything(), 5, 20).await.expect("search");

        assert_eq!(keys(&hits), [items[0].key]);
        assert!(hits[0].snippet.contains("platypus"), "{}", hits[0].snippet);
        assert!(hits[0].snippet.chars().count() <= 20, "{}", hits[0].snippet);
    }

    #[rstest]
    #[tokio::test]
    async fn search_returns_empty_for_zero_limit_or_inverted_range(#[future(awt)] opened: Opened) {
        let Opened {
            dir: _dir,
            store,
            index,
        } = opened;
        let items = written(&store, [
            started(1, "gedit", "notes", ago(10)),
            snapshot(1, ago(9), window("quokka")),
        ])
        .await;
        index.add(items).await.expect("index");

        assert!(
            search(&store, &index, "quokka", everything(), 0, SNIPPET_CHARS)
                .await
                .expect("zero limit")
                .is_empty()
        );
        let inverted = SegmentFilter {
            from: ago(1),
            to: ago(20),
            ..everything()
        };
        assert!(
            search(&store, &index, "quokka", inverted, 10, SNIPPET_CHARS)
                .await
                .expect("inverted range")
                .is_empty()
        );
    }
}
