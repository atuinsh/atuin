use std::num::NonZeroUsize;
use std::pin::Pin;

use futures::{Stream, StreamExt, stream};

mod chunked;
mod merge;

pub use chunked::{ChunkedStream, Items};
pub use merge::{EitherOrBoth, try_merge_join, try_merge_join_by};

/// Group adjacent stream items that share a key into chunks of at most `max` items.
///
/// Like itertools' `chunk_by`, but a run longer than `max` is split into several chunks instead
/// of one unbounded one.
///
/// # Examples
///
/// ```
/// use std::num::NonZeroUsize;
///
/// use atuin_common::futures::stream::chunk_by_bounded;
/// use futures::{StreamExt, executor::block_on, stream};
///
/// // each chunk is paired with its key; `max` is large enough that it never splits a run
/// let chunks: Vec<(i32, Vec<i32>)> = block_on(
///     chunk_by_bounded(stream::iter([1, 1, 1, 2, 2, 3]), NonZeroUsize::new(5).unwrap(), |x| *x)
///         .collect(),
/// );
/// assert_eq!(chunks, vec![(1, vec![1, 1, 1]), (2, vec![2, 2]), (3, vec![3])]);
///
/// // a run longer than `max` is split at the bound, so its key repeats
/// let chunks: Vec<(i32, Vec<i32>)> = block_on(
///     chunk_by_bounded(stream::iter([1, 1, 1, 1]), NonZeroUsize::new(2).unwrap(), |x| *x).collect(),
/// );
/// assert_eq!(chunks, vec![(1, vec![1, 1]), (1, vec![1, 1])]);
/// ```
pub fn chunk_by_bounded<S, K, F>(
    stream: S,
    max: NonZeroUsize,
    key: F,
) -> impl Stream<Item = (K, Vec<S::Item>)>
where
    S: Stream + Unpin,
    K: PartialEq,
    F: FnMut(&S::Item) -> K,
{
    let max = max.get();
    stream::unfold((stream.peekable(), key), move |(mut stream, mut key)| async move {
        let target = key(Pin::new(&mut stream).peek().await?);

        let mut chunk = Vec::new();
        while chunk.len() < max {
            match Pin::new(&mut stream).peek().await {
                Some(item) if key(item) == target => {}
                _ => break,
            }

            // The peek above returned `Some`, so `next` does too.
            chunk.push(stream.next().await.expect("peeked item is present"));
        }

        Some(((target, chunk), (stream, key)))
    })
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use futures::executor::block_on;
    use futures::{Stream, StreamExt, stream};
    use proptest::prelude::*;
    use rstest::rstest;

    use super::chunk_by_bounded;

    /// Run the combinator over an in-memory sequence, grouping by value equality, and drop the
    /// per-chunk key so the assertions read as plain chunk shapes.
    fn chunks_of(items: Vec<i32>, max: usize) -> Vec<Vec<i32>> {
        let max = NonZeroUsize::new(max).expect("test max is non-zero");
        block_on(
            chunk_by_bounded(stream::iter(items), max, |x| *x).map(|(_, chunk)| chunk).collect(),
        )
    }

    fn poll_now<S: Stream + Unpin>(s: &mut S) -> Poll<Option<S::Item>> {
        let w = futures::task::noop_waker();
        let mut cx = Context::from_waker(&w);
        Pin::new(s).poll_next(&mut cx)
    }

    fn scheduled_items(
        items: Vec<i32>,
        schedule: Vec<bool>,
    ) -> impl Stream<Item = i32> + Send + Unpin {
        enum Step {
            Pending,
            Yield(i32),
        }
        let mut sched = schedule.into_iter();
        let mut steps = std::collections::VecDeque::new();
        for item in items {
            if sched.next().unwrap_or(false) {
                steps.push_back(Step::Pending);
            }
            steps.push_back(Step::Yield(item));
        }
        stream::poll_fn(move |cx| match steps.pop_front() {
            Some(Step::Pending) => {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
            Some(Step::Yield(v)) => Poll::Ready(Some(v)),
            None => Poll::Ready(None),
        })
    }

    #[rstest]
    fn huge_max_keeps_a_run_whole() {
        assert_eq!(chunks_of(vec![1, 1, 1], usize::MAX), [[1, 1, 1]]);
    }

    #[test]
    fn sub_max_run_withheld_until_a_differing_key_is_peeked() {
        let (tx, rx) = futures::channel::mpsc::unbounded::<i32>();
        let mut s = Box::pin(chunk_by_bounded(rx, NonZeroUsize::new(3).unwrap(), |x| *x));

        tx.unbounded_send(1).unwrap();
        tx.unbounded_send(1).unwrap();
        assert!(poll_now(&mut s).is_pending());

        tx.unbounded_send(2).unwrap();
        assert_eq!(poll_now(&mut s), Poll::Ready(Some((1, vec![1, 1]))));

        assert!(poll_now(&mut s).is_pending());
    }

    #[test]
    fn full_chunk_emits_without_peeking_past_the_bound() {
        let (tx, rx) = futures::channel::mpsc::unbounded::<i32>();
        let mut s = Box::pin(chunk_by_bounded(rx, NonZeroUsize::new(2).unwrap(), |x| *x));

        tx.unbounded_send(1).unwrap();
        tx.unbounded_send(1).unwrap();
        assert_eq!(poll_now(&mut s), Poll::Ready(Some((1, vec![1, 1]))));
    }

    proptest! {
        /// The properties that fully characterise `chunk_by_bounded`, over arbitrary input. The
        /// small key domain makes runs of equal keys common.
        #[test]
        fn key_tagged_invariants(
            items in prop::collection::vec((0u8..3, any::<u8>()), 0..50),
            max in 1usize..8,
        ) {
            let size = NonZeroUsize::new(max).expect("proptest max is non-zero");
            let chunks: Vec<(u8, Vec<(u8, u8)>)> =
                block_on(chunk_by_bounded(stream::iter(items.clone()), size, |&(t, _)| t).collect());

            let flat: Vec<(u8, u8)> = chunks.iter().flat_map(|(_, c)| c.iter().copied()).collect();
            prop_assert_eq!(&flat, &items);

            for (k, c) in &chunks {
                prop_assert!(!c.is_empty());
                prop_assert!(c.len() <= max);
                prop_assert!(c.iter().all(|(t, _)| t == k));
            }

            for pair in chunks.windows(2) {
                if pair[0].1.len() < max {
                    prop_assert_ne!(pair[0].0, pair[1].0);
                }
            }
        }

        #[test]
        fn grouping_is_invariant_to_upstream_readiness(
            items in prop::collection::vec(0i32..4, 0..50),
            max in 1usize..8,
            schedule in prop::collection::vec(any::<bool>(), 0..60),
        ) {
            let size = NonZeroUsize::new(max).expect("proptest max is non-zero");
            let scheduled: Vec<Vec<i32>> = block_on(
                chunk_by_bounded(scheduled_items(items.clone(), schedule), size, |x| *x)
                    .map(|(_, c)| c)
                    .collect(),
            );
            prop_assert_eq!(scheduled, chunks_of(items, max));
        }
    }
}
