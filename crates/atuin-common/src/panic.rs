//! Utilities for panics: what a caught one said, what to undo when one aborts the process, and how
//! to keep one from aborting it.

use std::any::Any;
use std::cell::Cell;
use std::fmt;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use parking_lot::{Mutex, Once};

/// The cleanups to run if a panic aborts this process.
static CLEANUPS: Cleanups = Cleanups::new();

thread_local! {
    /// What to run if this thread panics, if a [`PanicContainment`] covers it.
    static CONTAINED: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
}

/// What a panic said, when it said it as text.
#[must_use]
pub fn message(panic: &(dyn Any + Send)) -> &str {
    panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("(not text)")
}

/// Runs a cleanup if a panic aborts the process while this is alive.
///
/// With `panic = "abort"`, a panic doesn't run any [`Drop`]. A guard whose `Drop` undoes something
/// that outlives the process, such as a terminal mode, holds one of these to undo it on a panic
/// too. With `panic = "unwind"`, the cleanup never runs, because the panic runs the guard's `Drop`
/// or is caught.
///
/// The cleanup runs on the thread that panicked, before the panic is reported. That thread may
/// hold any lock, so the cleanup must not wait for one without a timeout.
///
/// The cleanup must not panic. A panic inside a panic hook aborts at once, which loses the older
/// cleanups and the report of the first panic. For example, `eprintln!` panics if stderr is
/// closed, and logging can fall back to it.
#[must_use = "the cleanup is forgotten as soon as this is dropped"]
pub struct AbortCleanup {
    cleanups: &'static Cleanups,
    id: u64,
}

impl AbortCleanup {
    pub fn new(cleanup: impl FnOnce() + Send + 'static) -> Self {
        Cleanups::install_hook();
        CLEANUPS.add(cleanup)
    }
}

impl Drop for AbortCleanup {
    fn drop(&mut self) {
        let mut pending = self.cleanups.pending.lock();
        let index = pending.iter().position(|(id, _)| *id == self.id);
        let forgotten = index.map(|index| pending.remove(index));
        // What the cleanup captured may take the lock as it drops.
        drop(pending);
        drop(forgotten);
    }
}

impl fmt::Debug for AbortCleanup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("AbortCleanup").field(&self.id).finish()
    }
}

/// Keeps a panic on the current thread from ending the process while this is alive.
///
/// With `panic = "abort"`, a panic on the thread runs `on_panic`, is reported, and then the thread
/// sleeps forever. No [`AbortCleanup`] runs, because the process goes on. With `panic = "unwind"`,
/// this does nothing, because the panic ends only the thread.
///
/// The sleeping thread never drops what it owns, and never releases a lock that it holds. So
/// `on_panic` must let go of what other threads wait for, such as a channel's receiver, and nothing
/// may join the thread. The thread also stays inside the panic hook, so `std::panic::set_hook`
/// blocks from then on.
///
/// `on_panic` must not panic, as in [`AbortCleanup`]. A thread can have one of these at a time.
#[must_use = "a panic is contained only until this is dropped"]
#[derive(Debug)]
pub struct PanicContainment {
    /// Belongs to the thread that made it.
    _not_send: PhantomData<*const ()>,
}

impl PanicContainment {
    pub fn new(on_panic: impl FnOnce() + 'static) -> Self {
        Cleanups::install_hook();
        CONTAINED.set(Some(Box::new(on_panic)));
        Self {
            _not_send: PhantomData,
        }
    }
}

impl Drop for PanicContainment {
    fn drop(&mut self) {
        CONTAINED.set(None);
    }
}

type Cleanup = Box<dyn FnOnce() + Send>;

struct Cleanups {
    next_id: AtomicU64,
    /// Oldest first.
    pending: Mutex<Vec<(u64, Cleanup)>>,
    /// Held while the cleanups run.
    running: Mutex<()>,
}

impl Cleanups {
    /// How long a second thread that panics waits for the first one's cleanups. The process ends
    /// as soon as either thread's hook returns.
    const WAIT: Duration = Duration::from_secs(2);

    const fn new() -> Self {
        Self {
            next_id: AtomicU64::new(0),
            pending: parking_lot::const_mutex(Vec::new()),
            running: parking_lot::const_mutex(()),
        }
    }

    /// Makes a panic run [`CLEANUPS`], or put its thread to sleep if a [`PanicContainment`] covers
    /// it. Does nothing if panics unwind.
    fn install_hook() {
        static HOOK: Once = Once::new();

        if cfg!(panic = "abort") {
            HOOK.call_once(|| {
                let previous = std::panic::take_hook();
                std::panic::set_hook(Box::new(move |info| {
                    // Fails if the thread is ending and has dropped its thread-locals.
                    let Some(on_panic) = CONTAINED.try_with(Cell::take).ok().flatten() else {
                        CLEANUPS.run();
                        return previous(info);
                    };
                    on_panic();
                    previous(info);
                    loop {
                        std::thread::park();
                    }
                }));
            });
        }
    }

    fn add(&'static self, cleanup: impl FnOnce() + Send + 'static) -> AbortCleanup {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.pending.lock().push((id, Box::new(cleanup)));
        AbortCleanup { cleanups: self, id }
    }

    /// Runs each cleanup once, the newest first, as `Drop` would. One that a cleanup adds is left
    /// alone, so that cleanups can't keep this from returning.
    fn run(&self) {
        let Some(_running) = self.running.try_lock_for(Self::WAIT) else {
            return;
        };
        let end = self.next_id.load(Ordering::Relaxed);
        // Unlocked before each cleanup, because a cleanup may hold a guard with one of its own.
        let next = || {
            let mut pending = self.pending.try_lock_for(Self::WAIT)?;
            let index = pending.iter().rposition(|(id, _)| *id < end)?;
            Some(pending.remove(index))
        };
        while let Some((_, cleanup)) = next() {
            cleanup();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::panic::catch_unwind;
    use std::sync::Arc;

    use rstest::{fixture, rstest};

    use super::*;

    /// Cleanups apart from the process's, which other tests add to.
    #[fixture]
    fn cleanups() -> &'static Cleanups {
        Box::leak(Box::new(Cleanups::new()))
    }

    #[rstest]
    fn an_abort_runs_the_cleanups_still_held_newest_first(cleanups: &'static Cleanups) {
        let ran = Arc::new(Mutex::new(Vec::new()));
        let add = |name: &'static str| {
            let ran = Arc::clone(&ran);
            cleanups.add(move || ran.lock().push(name))
        };
        let _first = add("first");
        let dropped = add("dropped");
        let _last = add("last");
        drop(dropped);

        cleanups.run();
        cleanups.run();

        assert_eq!(*ran.lock(), ["last", "first"]);
    }

    #[rstest]
    fn a_cleanup_can_add_and_drop_others(cleanups: &'static Cleanups) {
        let ran = Arc::new(Mutex::new(Vec::new()));
        let add = |name: &'static str| {
            let ran = Arc::clone(&ran);
            cleanups.add(move || ran.lock().push(name))
        };
        let _oldest = add("oldest");
        let held = add("held by the next one");
        let added = Arc::new(Mutex::new(None));
        let _newest = cleanups.add({
            let (ran, added) = (Arc::clone(&ran), Arc::clone(&added));
            move || {
                drop(held);
                *added.lock() = Some(cleanups.add(|| panic!("added during the run")));
                ran.lock().push("newest");
            }
        });

        cleanups.run();

        assert_eq!(*ran.lock(), ["newest", "oldest"]);
    }

    /// Tests are always built to unwind, where a panic that something catches must not undo what
    /// the rest of the process is still using.
    #[rstest]
    fn a_caught_panic_leaves_the_cleanups_alone() {
        let ran = Arc::new(Mutex::new(false));
        let cleanup = AbortCleanup::new({
            let ran = Arc::clone(&ran);
            move || *ran.lock() = true
        });
        catch_unwind(|| panic!("caught")).expect_err("a panic");
        assert!(!*ran.lock());
        drop(cleanup);
    }

    #[rstest]
    fn reads_the_text_of_a_panic() {
        let literal = catch_unwind(|| panic!("literal")).expect_err("a panic");
        let formatted = catch_unwind(|| panic!("formatted {}", 1)).expect_err("a panic");
        let other = catch_unwind(|| std::panic::panic_any(7_u8)).expect_err("a panic");

        assert_eq!(message(&*literal), "literal");
        assert_eq!(message(&*formatted), "formatted 1");
        assert_eq!(message(&*other), "(not text)");
    }
}
