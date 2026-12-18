//! Test-only hook points in session capture and derived-table rebuilds.

use std::fmt::Debug;

use atuin_common::futures::Backoff;
use futures::future::BoxFuture;

/// Where a test hook runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Point {
    /// Inside [`super::AiHarnessSessionCapture::rebuild`], after acquiring the capture lock and
    /// broadcasting [`super::StoreState::Recovering`], before rebuilding derived tables.
    RebuildLocked,
    /// Capture is handling a line, after its session read opened if needed and before its
    /// bookkeeping is set up. A panic fault panics line handling.
    Capturing,
    /// Capture is about to persist a batch via [`atuin_client::ai_session::AiSessionStore::push_all`].
    /// A panic fault panics the capture task.
    CapturePushing,
    /// An append is about to wait for the capture lock.
    Appending,
    /// Warm-up of a resumed session is about to run a database query. A fault fails the step.
    WarmRead(WarmStep),
}

/// A query step during resumed-session warm-up (see [`Point::WarmRead`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarmStep {
    /// Reading the session row.
    Session,
    /// Reading the last message of the session.
    Last,
    /// Reading synthetic source ids of the session.
    Synthetic,
    /// Reading title changes of the session.
    Titles,
}

/// Payload of a panic that [`Fault::Panic`] injects.
pub const INJECTED_PANIC: &str = "injected panic";

/// Action that a hook instructs the instrumented step to take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    None,
    Fail,
    Panic,
}

pub trait Hooks: Send + Sync + Debug {
    fn at(&self, point: Point) -> BoxFuture<'_, Fault>;

    /// Backoff that session warm-up waits out between failed attempts.
    fn warm_backoff(&self) -> Backoff {
        super::WARM_BACKOFF
    }
}
