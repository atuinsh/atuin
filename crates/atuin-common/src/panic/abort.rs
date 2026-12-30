//! Guards for what to undo if a panic aborts the process.

use std::cell::Cell;
use std::marker::PhantomData;
use std::thread::ThreadId;

use super::handler::{HandlerId, HandlerRegistry};

thread_local! {
    /// This thread's id, once it has made an [`OnThreadPanicAbort`].
    static ACTIVE_THREAD: Cell<Option<ThreadId>> = const { Cell::new(None) };
}

/// Runs a cleanup if a panic aborts the process while this is alive.
///
/// The cleanup runs on the thread that panicked, before the panic is reported.
///
///   - All panic handlers have to finish within 2s.
///   - Do not panic inside the handler. That will prevent all other handlers from being covered.
#[must_use = "the cleanup is forgotten as soon as this is dropped"]
#[derive(Debug)]
pub struct OnPanicAbort(HandlerId);

impl OnPanicAbort {
    pub fn new(cleanup: Box<impl FnOnce() + Send + 'static>) -> Self {
        Self(HandlerRegistry::get().attach(cleanup))
    }
}

impl Drop for OnPanicAbort {
    fn drop(&mut self) {
        HandlerRegistry::get().detach(self.0);
    }
}

/// Like [`OnPanicAbort`], but runs the cleanup only if the current thread is the one that panics.
#[must_use = "the cleanup is forgotten as soon as this is dropped"]
#[derive(Debug)]
pub struct OnThreadPanicAbort {
    _cleanup: OnPanicAbort,
    _not_send: PhantomData<*const ()>,
}

impl OnThreadPanicAbort {
    pub fn new(cleanup: Box<impl FnOnce() + Send + 'static>) -> Self {
        let thread = std::thread::current().id();
        ACTIVE_THREAD.set(Some(thread));

        Self {
            _cleanup: OnPanicAbort::new(Box::new(move || {
                if ACTIVE_THREAD.get() == Some(thread) {
                    cleanup();
                }
            })),

            _not_send: PhantomData,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::panic::catch_unwind;
    use std::sync::Arc;

    use parking_lot::Mutex;
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::this_thread(false, true)]
    #[case::another_thread(true, false)]
    fn a_cleanup_for_the_active_thread_runs_only_there(
        #[case] panic_elsewhere: bool,
        #[case] runs: bool,
    ) {
        let ran = Arc::new(Mutex::new(false));
        let guard = OnThreadPanicAbort::new(Box::new({
            let ran = Arc::clone(&ran);
            move || *ran.lock() = true
        }));
        let OnThreadPanicAbort {
            _cleanup: OnPanicAbort(id),
            ..
        } = &guard;
        // Taken out to run alone, because other tests have cleanups in the same registry.
        let cleanup = HandlerRegistry::get().detach(*id).unwrap();

        if panic_elsewhere {
            std::thread::spawn(|| {
                let _own = OnThreadPanicAbort::new(Box::new(|| {}));
                cleanup();
            })
            .join()
            .unwrap();
        } else {
            cleanup();
        }

        assert_eq!(*ran.lock(), runs);
    }

    /// Tests are always built to unwind, where a panic that something catches must not undo what
    /// the rest of the process is still using.
    #[rstest]
    fn a_caught_panic_leaves_the_cleanups_alone() {
        let ran = Arc::new(Mutex::new(false));
        let cleanup = OnPanicAbort::new(Box::new({
            let ran = Arc::clone(&ran);
            move || *ran.lock() = true
        }));
        catch_unwind(|| panic!("caught")).expect_err("a panic");
        assert!(!*ran.lock());
        drop(cleanup);
    }
}
