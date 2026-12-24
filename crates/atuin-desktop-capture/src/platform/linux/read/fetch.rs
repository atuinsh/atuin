//! Helpers for the fetches that a read runs concurrently.

use futures::future::OptionFuture;

/// Runs `fetch` when there is one.
pub async fn optional<T>(fetch: Option<impl Future<Output = Option<T>>>) -> Option<T> {
    OptionFuture::from(fetch).await.flatten()
}

/// A result paired with the index of the element that it was fetched for.
pub struct Indexed<T> {
    pub index: usize,
    pub value: T,
}
