use std::sync::atomic::{AtomicU64, Ordering};

/// Names a handler in a [`HandlerRegistry`](super::HandlerRegistry). A newer handler has a greater id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct HandlerId(u64);

/// The [`HandlerId`] that the next handler will get.
pub struct AtomicHandlerId(AtomicU64);

impl AtomicHandlerId {
    pub const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    pub fn load(&self) -> HandlerId {
        HandlerId(self.0.load(Ordering::Relaxed))
    }

    /// Move on to the next id, and return the one before it.
    pub fn fetch_increment(&self) -> HandlerId {
        HandlerId(self.0.fetch_add(1, Ordering::Relaxed))
    }
}
