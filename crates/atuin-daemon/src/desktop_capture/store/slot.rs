//! Lifecycle management for the open fjall database: locking, reopening after rewrites, background
//! flushing, and graceful closing.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use atuin_domain::record::HostId;
use parking_lot::Mutex;
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};
use tokio::time::Instant;
use tracing::{info, warn};
use uuid::Uuid;

use super::directory::StoreDir;
use super::evict::Evictor;
use super::keyspaces::{Carried, Keyspaces};
use super::model::{Evicted, StoreError};
use super::open::OpenSegments;
use super::query::View;
use super::rewrite::{self, Rewritten};
use crate::disk_budget::DiskUsage;
use crate::flusher::{Flusher, Persist as _};

/// The name of the store in the flusher's log.
const FLUSHER_NAME: &str = "desktop capture";

/// How long a rewrite waits before each further attempt to open its rewritten database.
pub(super) const REOPEN_DELAYS: [Duration; 2] =
    [Duration::from_millis(100), Duration::from_secs(1)];

/// The shortest time between two attempts of the operations to open a rewritten database that
/// failed to open.
pub(super) const REOPEN_INTERVAL: Duration = Duration::from_mins(1);

/// The keyspaces and the process's own state of them.
pub(super) struct Inner {
    keyspaces: Arc<Keyspaces>,
    open: OpenSegments,
    evictor: Evictor,
    /// Declared last, so that the store directory stays locked until the database has closed.
    dir: StoreDir,
}

impl Inner {
    pub(super) fn keyspaces(&self) -> &Keyspaces {
        &self.keyspaces
    }

    /// The segments that this process has open.
    pub(super) const fn open_segments(&self) -> &OpenSegments {
        &self.open
    }

    /// Deletes the oldest ended segments, as [`Evictor::evict`] does.
    pub(super) fn evict(&self, bytes: u64) -> Result<Evicted, StoreError> {
        self.evictor.evict(&self.keyspaces, bytes)
    }

    pub(super) fn view(&self) -> View<'_> {
        View::new(&self.keyspaces, &self.open)
    }

    /// Removes the generations that a failed removal left on disk.
    pub(super) fn remove_replaced(&self) -> Result<(), StoreError> {
        if self.dir.owes_removal() {
            self.dir.remove_replaced().map_err(StoreError::Files)?;
        }
        Ok(())
    }
}

/// A store whose rewritten database failed to open.
///
/// The store directory stays locked, so that no other process opens the store while this
/// process tries to open the database again.
struct Unopened {
    carried: Carried,
    open: OpenSegments,
    evictor: Evictor,
    dir: StoreDir,
    error: Arc<StoreError>,
    /// The earliest time at which an operation tries to open the database again.
    retry_at: Instant,
}

impl Unopened {
    fn reopen(mut self: Box<Self>) -> Result<Inner, Box<Self>> {
        match Keyspaces::reopen(self.dir.database(), &self.carried) {
            Ok(keyspaces) => {
                let Self {
                    open, evictor, dir, ..
                } = *self;
                Ok(Inner {
                    keyspaces: Arc::new(keyspaces),
                    open,
                    evictor,
                    dir,
                })
            }
            Err(error) => {
                warn!(%error, "could not open the rewritten desktop capture store again");
                self.error = Arc::new(error);
                Err(self)
            }
        }
    }
}

/// A read guard over the open [`Inner`] store, keeping [`Slot`] private to this module.
pub(super) struct OpenGuard(OwnedRwLockReadGuard<Slot, Inner>);

impl std::ops::Deref for OpenGuard {
    type Target = Inner;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// What the store holds.
enum Slot {
    Open(Arc<Inner>),
    Unopened(Box<Unopened>),
    Closed,
}

impl Slot {
    fn open(&self) -> Option<&Inner> {
        match self {
            Self::Open(inner) => Some(inner),
            Self::Unopened(_) | Self::Closed => None,
        }
    }

    /// The error of an operation on a store that isn't open.
    fn unavailable(&self) -> StoreError {
        match self {
            Self::Unopened(unopened) => StoreError::Reopen(Arc::clone(&unopened.error)),
            Self::Open(_) | Self::Closed => StoreError::Closed,
        }
    }
}

/// What keeps the open store's files current, and what shows a failure of the store.
#[derive(Clone, Default)]
struct Upkeep {
    flusher: Arc<Mutex<Option<Flusher>>>,
    /// Why the store isn't open, when its rewritten database fails to open.
    failure: Arc<Mutex<Option<Arc<StoreError>>>>,
}

impl Upkeep {
    /// Puts what an attempt to open a rewritten database left in `slot`.
    fn settle(
        &self,
        slot: &mut Slot,
        reopened: Result<Arc<Inner>, Box<Unopened>>,
    ) -> Result<(), StoreError> {
        match reopened {
            Ok(inner) => {
                self.start_flusher(&inner);
                *self.failure.lock() = None;
                *slot = Slot::Open(inner);
                Ok(())
            }
            Err(mut unopened) => {
                unopened.retry_at = Instant::now() + REOPEN_INTERVAL;
                *self.failure.lock() = Some(Arc::clone(&unopened.error));
                *slot = Slot::Unopened(unopened);
                Err(slot.unavailable())
            }
        }
    }

    fn clear_failure(&self) {
        *self.failure.lock() = None;
    }

    fn start_flusher(&self, inner: &Inner) {
        let flusher = Flusher::spawn(Arc::downgrade(&inner.keyspaces), FLUSHER_NAME);
        *self.flusher.lock() = Some(flusher);
    }

    async fn stop_flusher(&self) {
        let flusher = self.flusher.lock().take();
        if let Some(flusher) = flusher {
            flusher.stop().await;
        }
    }
}

/// Shared handle to the store's [`Slot`], [`Upkeep`], and running [`DiskUsage`].
#[derive(Clone)]
pub(super) struct SlotHandle {
    /// Each operation holds a read guard while it runs, so that [`close`](Self::close) and
    /// [`rewrite`](Self::rewrite) wait for the operations in flight.
    inner: Arc<RwLock<Slot>>,
    upkeep: Upkeep,
    usage: Arc<DiskUsage>,
}

impl SlotHandle {
    pub(super) async fn open(dir: PathBuf, host: HostId) -> Result<Self, StoreError> {
        atuin_common::fs::private::ensure_private_dir(&dir).await.map_err(StoreError::Directory)?;
        let inner = tokio::task::spawn_blocking(move || {
            let dir = StoreDir::lock(dir)?;
            let keyspaces = Keyspaces::open(dir.database(), host)?;
            Ok::<_, StoreError>(Inner {
                keyspaces: Arc::new(keyspaces),
                open: OpenSegments::default(),
                evictor: Evictor::default(),
                dir,
            })
        })
        .await
        .expect("a desktop capture store task panicked")?;
        let usage = inner.keyspaces.usage();
        let upkeep = Upkeep::default();
        upkeep.start_flusher(&inner);
        Ok(Self {
            inner: Arc::new(RwLock::new(Slot::Open(Arc::new(inner)))),
            upkeep,
            usage,
        })
    }

    pub(super) fn failure(&self) -> Option<Arc<StoreError>> {
        self.upkeep.failure.lock().clone()
    }

    pub(super) fn estimated_disk_space(&self) -> u64 {
        self.usage.get()
    }

    /// Advances the record-id watermark on either an open store or an unopened rewritten store so
    /// the watermark survives until reopening succeeds.
    pub(super) async fn follow(&self, id: Uuid) -> Result<(), StoreError> {
        {
            let guard = self.inner.read().await;
            match &*guard {
                Slot::Open(inner) => {
                    inner.keyspaces.follow(id);
                    return Ok(());
                }
                Slot::Closed => return Err(StoreError::Closed),
                Slot::Unopened(_) => {}
            }
        }
        let mut guard = self.inner.write().await;
        match &mut *guard {
            Slot::Open(inner) => {
                inner.keyspaces.follow(id);
                Ok(())
            }
            Slot::Unopened(unopened) => {
                unopened.carried.follow(id);
                Ok(())
            }
            Slot::Closed => Err(StoreError::Closed),
        }
    }

    pub(super) async fn close(&self) -> Result<(), StoreError> {
        let slot = std::mem::replace(&mut *self.inner.write().await, Slot::Closed);
        self.upkeep.clear_failure();
        let Slot::Open(inner) = slot else {
            return Ok(());
        };
        self.upkeep.stop_flusher().await;
        // No operation and no flusher holds the store now, so this is the last reference, and
        // dropping it at the end of the task closes the database.
        tokio::task::spawn_blocking(move || inner.keyspaces.persist())
            .await
            .expect("a desktop capture store task panicked")?;
        Ok(())
    }

    pub(super) async fn blocking<T, F>(&self, work: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&Inner) -> Result<T, StoreError> + Send + 'static,
    {
        let inner = self.open_inner().await?;
        tokio::task::spawn_blocking(move || work(&inner))
            .await
            .expect("a desktop capture store task panicked")
    }

    /// A read guard of the open store.
    ///
    /// When the store's rewritten database failed to open, the call first tries to open the
    /// database again, at most once per [`REOPEN_INTERVAL`].
    pub(super) async fn open_inner(&self) -> Result<OpenGuard, StoreError> {
        let guard = Arc::clone(&self.inner).read_owned().await;
        let guard = match OwnedRwLockReadGuard::try_map(guard, Slot::open) {
            Ok(inner) => return Ok(OpenGuard(inner)),
            Err(guard) => guard,
        };
        if !matches!(*guard, Slot::Unopened(_)) {
            return Err(guard.unavailable());
        }
        drop(guard);
        let slot = Arc::clone(&self.inner).write_owned().await;
        // The attempt runs in a task of its own, so that a caller that stops waiting can't
        // leave the slot empty.
        let upkeep = self.upkeep.clone();
        let reopen = tokio::spawn(async move {
            let mut slot = slot;
            let Slot::Unopened(unopened) = &*slot else {
                return slot;
            };
            if Instant::now() < unopened.retry_at {
                return slot;
            }
            let Slot::Unopened(unopened) = std::mem::replace(&mut *slot, Slot::Closed) else {
                unreachable!("the slot holds an unopened store");
            };
            let reopened = tokio::task::spawn_blocking(move || unopened.reopen().map(Arc::new))
                .await
                .expect("a desktop capture store task panicked");
            if upkeep.settle(&mut slot, reopened).is_ok() {
                info!("opened the rewritten desktop capture store");
            }
            slot
        });
        let slot = reopen.await.expect("a desktop capture store reopen panicked");
        OwnedRwLockReadGuard::try_map(OwnedRwLockWriteGuard::downgrade(slot), Slot::open)
            .map(OpenGuard)
            .map_err(|guard| guard.unavailable())
    }

    pub(super) async fn rewrite(&self) -> Result<(), StoreError> {
        let slot = Arc::clone(&self.inner).write_owned().await;
        let upkeep = self.upkeep.clone();
        let rewrite = tokio::spawn(async move {
            let mut slot = slot;
            let inner = match std::mem::replace(&mut *slot, Slot::Closed) {
                Slot::Open(inner) => inner,
                other => {
                    *slot = other;
                    return Err(slot.unavailable());
                }
            };
            // The flusher holds the keyspaces during a persist, so it stops before the rewrite
            // takes the keyspaces over.
            upkeep.stop_flusher().await;
            let outcome = tokio::task::spawn_blocking(move || rewrite_inner(inner))
                .await
                .expect("a desktop capture store task panicked");
            match outcome {
                RewriteOutcome::Open { inner, result } => {
                    upkeep.settle(&mut slot, Ok(inner))?;
                    result
                }
                RewriteOutcome::Unopened(unopened) => {
                    let reopened = reopen_with_delays(unopened).await;
                    upkeep.settle(&mut slot, reopened)
                }
            }
        });
        rewrite.await.expect("a desktop capture store rewrite panicked")
    }

    #[cfg(test)]
    pub(super) fn keyspaces(&self) -> Arc<Keyspaces> {
        let slot = self.inner.try_read().expect("no store is closing in a test");
        Arc::clone(&slot.open().expect("the store is open").keyspaces)
    }
}

/// What a rewrite of the store left.
enum RewriteOutcome {
    /// The store to use from now on, which is the old store when the rewrite failed before its
    /// commit.
    Open {
        inner: Arc<Inner>,
        result: Result<(), StoreError>,
    },
    Unopened(Box<Unopened>),
}

fn rewrite_inner(inner: Arc<Inner>) -> RewriteOutcome {
    let Ok(Inner {
        keyspaces,
        open,
        evictor,
        mut dir,
    }) = Arc::try_unwrap(inner)
    else {
        unreachable!("an operation holds the store while the store is locked for writing");
    };
    let Ok(keyspaces) = Arc::try_unwrap(keyspaces) else {
        unreachable!("an operation or the flusher holds the keyspaces during a rewrite");
    };
    let (keyspaces, result) = match rewrite::rewrite(keyspaces, &mut dir) {
        Rewritten::Done { keyspaces, removal } => (keyspaces, removal),
        Rewritten::Kept { keyspaces, error } => (keyspaces, Err(error)),
        Rewritten::Unopened { carried, error } => {
            return RewriteOutcome::Unopened(Box::new(Unopened {
                carried,
                open,
                evictor,
                dir,
                error: Arc::new(error),
                retry_at: Instant::now(),
            }));
        }
    };
    RewriteOutcome::Open {
        inner: Arc::new(Inner {
            keyspaces: Arc::new(keyspaces),
            open,
            evictor,
            dir,
        }),
        result,
    }
}

/// Tries to open a rewritten database again after each of [`REOPEN_DELAYS`].
async fn reopen_with_delays(mut unopened: Box<Unopened>) -> Result<Arc<Inner>, Box<Unopened>> {
    for delay in REOPEN_DELAYS {
        tokio::time::sleep(delay).await;
        let reopened = tokio::task::spawn_blocking(move || unopened.reopen())
            .await
            .expect("a desktop capture store task panicked");
        match reopened {
            Ok(inner) => return Ok(Arc::new(inner)),
            Err(failed) => unopened = failed,
        }
    }
    Err(unopened)
}
