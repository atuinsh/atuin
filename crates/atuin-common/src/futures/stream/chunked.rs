use std::num::NonZeroUsize;
use std::pin::Pin;
use std::task::{Context, Poll};

use futures::{Stream, StreamExt, TryStreamExt, stream};

/// A chunked stream is a stream that holds `Vec<T>` as its items.
///
/// It provides useful helper utilities that allow you to iterate over each element.
///
///   - [`Self::map`], for example, enables you to map over each element of the stream elements, at
///     the scalar level.
///   - [`Self::items`] gives you a new stream, that's a 1-dimensional stream over each element of
///     the stream.
///
/// The convenience this stream enables is to do
///
/// ```
/// use atuin_common::futures::stream::ChunkedStream;
/// use futures::{StreamExt, executor::block_on};
///
/// let doubled = ChunkedStream::from_chunks([vec![1, 2], vec![3, 4]]).map(|i| i * 2);
/// let chunks: Vec<Vec<i32>> = block_on(doubled.collect());
/// assert_eq!(chunks, vec![vec![2, 4], vec![6, 8]]);
/// ```
#[must_use]
pub struct ChunkedStream<T> {
    inner: Pin<Box<dyn Stream<Item = Vec<T>> + Send>>,
}

impl<T: Send + 'static> ChunkedStream<T> {
    pub fn new(chunks: impl Stream<Item = Vec<T>> + Send + 'static) -> Self {
        Self {
            inner: Box::pin(chunks),
        }
    }

    pub fn empty() -> Self {
        Self::from_chunks(std::iter::empty())
    }

    pub fn from_chunks<I>(chunks: I) -> Self
    where
        I: IntoIterator<Item = Vec<T>>,
        I::IntoIter: Send + 'static,
    {
        Self::new(stream::iter(chunks))
    }

    /// Chunk `items` into groups of `chunk` size.
    pub fn from_items<I>(items: I, chunk: NonZeroUsize) -> Self
    where
        I: IntoIterator<Item = T>,
        I::IntoIter: Send + 'static,
    {
        Self::new(stream::iter(items).chunks(chunk.get()))
    }

    pub fn map<U, F>(self, mut f: F) -> ChunkedStream<U>
    where
        U: Send + 'static,
        F: FnMut(T) -> U + Send + 'static,
    {
        ChunkedStream::new(self.inner.map(move |chunk| chunk.into_iter().map(&mut f).collect()))
    }

    pub fn items(self) -> Items<T> {
        Items {
            inner: Box::pin(self.inner.flat_map(stream::iter)),
        }
    }
}

impl<T: Send + 'static, E: Send + 'static> ChunkedStream<Result<T, E>> {
    pub fn from_error(err: E) -> Self {
        Self::from_chunks([vec![Err(err)]])
    }

    pub async fn try_collect<C: Default + Extend<T>>(self) -> Result<C, E> {
        self.items().try_collect().await
    }
}

impl<T: Send + 'static> FromIterator<Vec<T>> for ChunkedStream<T> {
    fn from_iter<I: IntoIterator<Item = Vec<T>>>(chunks: I) -> Self {
        #[allow(clippy::needless_collect)]
        Self::from_chunks(chunks.into_iter().collect::<Vec<_>>())
    }
}

impl<T> Stream for ChunkedStream<T> {
    type Item = Vec<T>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.get_mut().inner.as_mut().poll_next(cx)
    }
}

#[must_use]
pub struct Items<T> {
    inner: Pin<Box<dyn Stream<Item = T> + Send>>,
}

impl<T> Stream for Items<T> {
    type Item = T;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.get_mut().inner.as_mut().poll_next(cx)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::num::NonZeroUsize;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering::SeqCst;
    use std::task::Poll;

    use futures::executor::block_on;
    use futures::{Stream, StreamExt, stream};
    use proptest::prelude::*;
    use rstest::rstest;

    use super::ChunkedStream;

    fn nz(n: usize) -> NonZeroUsize {
        NonZeroUsize::new(n).expect("test chunk size is non-zero")
    }

    fn scheduled(
        chunks: Vec<Vec<i32>>,
        schedule: Vec<bool>,
    ) -> impl Stream<Item = Vec<i32>> + Send {
        enum Step {
            Pending,
            Yield(Vec<i32>),
        }
        let mut sched = schedule.into_iter();
        let mut steps = VecDeque::new();
        for chunk in chunks {
            if sched.next().unwrap_or(false) {
                steps.push_back(Step::Pending);
            }
            steps.push_back(Step::Yield(chunk));
        }
        stream::poll_fn(move |cx| match steps.pop_front() {
            Some(Step::Pending) => {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
            Some(Step::Yield(c)) => Poll::Ready(Some(c)),
            None => Poll::Ready(None),
        })
    }

    #[test]
    fn empty_yields_no_chunks_not_one_empty_chunk() {
        assert_eq!(
            block_on(ChunkedStream::<i32>::empty().collect::<Vec<Vec<i32>>>()),
            Vec::<Vec<i32>>::new()
        );
        assert_eq!(
            block_on(ChunkedStream::<i32>::empty().items().collect::<Vec<i32>>()),
            Vec::<i32>::new()
        );
    }

    #[rstest]
    #[case(vec![vec![Ok(1), Ok(2)], vec![Ok(3)]], Ok(vec![1, 2, 3]))]
    #[case(vec![vec![Ok(1), Err("boom")], vec![Ok(3)]], Err("boom"))]
    fn try_collect_gathers_ok_or_short_circuits_first_error(
        #[case] chunks: Vec<Vec<Result<i32, &'static str>>>,
        #[case] expected: Result<Vec<i32>, &'static str>,
    ) {
        let s: ChunkedStream<Result<i32, &str>> = ChunkedStream::from_chunks(chunks);
        assert_eq!(block_on(s.try_collect()), expected);
    }

    #[test]
    fn from_error_is_one_err_chunk() {
        let s: ChunkedStream<Result<i32, &str>> = ChunkedStream::from_error("boom");
        let chunks: Vec<Vec<Result<i32, &str>>> = block_on(s.collect());
        assert_eq!(chunks, vec![vec![Err("boom")]]);
    }

    #[test]
    fn constructors_pull_lazily() {
        let count = Arc::new(AtomicUsize::new(0));
        let c = count.clone();
        let counted = (0..10).inspect(move |_| {
            c.fetch_add(1, SeqCst);
        });
        let mut s = ChunkedStream::from_items(counted, nz(2));
        assert_eq!(count.load(SeqCst), 0);
        assert_eq!(block_on(s.next()), Some(vec![0, 1]));
        assert_eq!(count.load(SeqCst), 2);

        let count = Arc::new(AtomicUsize::new(0));
        let c = count.clone();
        let counted = (0..5).map(move |x| {
            c.fetch_add(1, SeqCst);
            vec![x]
        });
        let mut s = ChunkedStream::from_chunks(counted);
        assert_eq!(count.load(SeqCst), 0);
        assert_eq!(block_on(s.next()), Some(vec![0]));
        assert_eq!(count.load(SeqCst), 1);
    }

    #[test]
    fn map_runs_closure_lazily_once_per_item() {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let mut s = ChunkedStream::from_chunks([vec![1, 2], vec![3]]).map(move |x| {
            c.fetch_add(1, SeqCst);
            x * 10
        });
        assert_eq!(calls.load(SeqCst), 0);
        assert_eq!(block_on(s.next()), Some(vec![10, 20]));
        assert_eq!(calls.load(SeqCst), 2);
    }

    #[test]
    fn try_collect_short_circuits_before_a_pending_tail() {
        let tail = stream::poll_fn(|_| -> Poll<Option<Vec<Result<i32, &str>>>> {
            panic!("polled past the first error")
        });
        let src = stream::iter([vec![Ok(1), Err("boom")]]).chain(tail);
        let s = ChunkedStream::new(src);
        assert_eq!(block_on(s.try_collect::<Vec<_>>()), Err("boom"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn streams_are_send_and_drive_by_reference() {
        let cs = ChunkedStream::from_items(0..6, nz(2));
        let flat: Vec<i32> =
            tokio::spawn(async move { cs.items().collect().await }).await.expect("task panicked");
        assert_eq!(flat, vec![0, 1, 2, 3, 4, 5]);

        let mut items = ChunkedStream::from_chunks([vec![1], vec![2, 3]]).items();
        let mut seen = Vec::new();
        while let Some(x) = items.next().await {
            seen.push(x);
        }
        assert_eq!(seen, vec![1, 2, 3]);
    }

    proptest! {
        #[test]
        fn chunk_views_agree(
            chunks in prop::collection::vec(prop::collection::vec(any::<i32>(), 0..5), 0..8),
        ) {
            let round: Vec<Vec<i32>> = block_on(ChunkedStream::from_chunks(chunks.clone()).collect());
            prop_assert_eq!(&round, &chunks);

            let via_from_iter: Vec<Vec<i32>> =
                block_on(chunks.clone().into_iter().collect::<ChunkedStream<i32>>().collect());
            prop_assert_eq!(&via_from_iter, &chunks);

            let items: Vec<i32> =
                block_on(ChunkedStream::from_chunks(chunks.clone()).items().collect());
            let expected: Vec<i32> = chunks.iter().flatten().copied().collect();
            prop_assert_eq!(&items, &expected);
        }

        #[test]
        fn map_commutes_with_items(
            chunks in prop::collection::vec(prop::collection::vec(any::<i32>(), 0..5), 0..8),
        ) {
            let f = |x: i32| x.to_string();

            let left: Vec<String> =
                block_on(ChunkedStream::from_chunks(chunks.clone()).map(f).items().collect());
            let right: Vec<String> =
                block_on(ChunkedStream::from_chunks(chunks.clone()).items().map(f).collect());
            let flat: Vec<String> = chunks.iter().flatten().map(|x| f(*x)).collect();
            prop_assert_eq!(&left, &right);
            prop_assert_eq!(&left, &flat);

            let mapped: Vec<Vec<String>> =
                block_on(ChunkedStream::from_chunks(chunks.clone()).map(f).collect());
            let in_lens: Vec<usize> = chunks.iter().map(Vec::len).collect();
            let out_lens: Vec<usize> = mapped.iter().map(Vec::len).collect();
            prop_assert_eq!(out_lens, in_lens);
        }

        #[test]
        fn items_flattens_under_arbitrary_pending(
            chunks in prop::collection::vec(prop::collection::vec(any::<i32>(), 0..6), 0..20),
            schedule in prop::collection::vec(any::<bool>(), 0..40),
        ) {
            let items: Vec<i32> = block_on(
                ChunkedStream::new(scheduled(chunks.clone(), schedule.clone())).items().collect(),
            );
            let expected: Vec<i32> = chunks.iter().flatten().copied().collect();
            prop_assert_eq!(items, expected);

            let round: Vec<Vec<i32>> =
                block_on(ChunkedStream::new(scheduled(chunks.clone(), schedule)).collect());
            prop_assert_eq!(round, chunks);
        }
    }
}
