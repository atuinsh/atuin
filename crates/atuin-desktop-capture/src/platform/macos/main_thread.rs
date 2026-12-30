//! The main thread's run loop, which is the only one that receives `NSWorkspace`
//! notifications.
//!
//! On a process without `NSApplication`, `NSWorkspace` posts its notifications only when the
//! main thread is running its run loop, regardless of which thread or queue registered the
//! observer. `frontmostApplication` also stays current only then.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{panic, ptr};

use core_foundation::base::TCFType;
use core_foundation::date::CFAbsoluteTimeGetCurrent;
use core_foundation::runloop::{
    CFRunLoop, CFRunLoopAddTimer, CFRunLoopGetMain, CFRunLoopRunInMode, CFRunLoopTimer,
    CFRunLoopTimerInvalidate, CFRunLoopTimerRef, kCFRunLoopDefaultMode,
};
use dispatch2::DispatchQueue;
use objc2::rc::autoreleasepool;

/// Whether the main thread is serving its run loop.
static SERVED: AtomicBool = AtomicBool::new(false);

/// The longest single wait of the run loop, in seconds. The loop waits again after it.
const WAIT_SECS: f64 = 1e9;

/// A run-loop timer that invalidates itself when dropped so it does not leak on the main run
/// loop after [`serve`] returns.
struct KeepaliveTimer(CFRunLoopTimer);

impl Drop for KeepaliveTimer {
    fn drop(&mut self) {
        // SAFETY: the timer is live.
        unsafe { CFRunLoopTimerInvalidate(self.0.as_concrete_TypeRef()) };
    }
}

/// Reports whether the current thread is the process's main thread.
pub fn is_main_thread() -> bool {
    // SAFETY: the function has no preconditions.
    unsafe { libc::pthread_main_np() == 1 }
}

/// Runs `work` on a new thread while the main thread runs its run loop.
///
/// # Panics
///
/// Panics when called on a thread other than the main thread, and when `work` panics.
pub fn serve<R: Send>(work: impl FnOnce() -> R + Send) -> R {
    assert!(is_main_thread(), "the main thread's run loop must run on the main thread");
    // A run loop without sources returns at once, so a timer that never fires keeps it
    // waiting.
    // SAFETY: the function has no preconditions.
    let now = unsafe { CFAbsoluteTimeGetCurrent() };
    let keepalive = KeepaliveTimer(CFRunLoopTimer::new(
        now + WAIT_SECS,
        WAIT_SECS,
        0,
        0,
        never_fires,
        ptr::null_mut(),
    ));
    // SAFETY: the function has no preconditions.
    let main = unsafe { CFRunLoopGetMain() };
    // SAFETY: `kCFRunLoopDefaultMode` is a constant symbol for the lifetime of the process.
    let mode = unsafe { kCFRunLoopDefaultMode };
    // SAFETY: the timer is live, the main run loop exists for the life of the process, and
    // `mode` is a valid run-loop mode.
    unsafe { CFRunLoopAddTimer(main, keepalive.0.as_concrete_TypeRef(), mode) };
    SERVED.store(true, Ordering::Release);
    let done = Arc::new(AtomicBool::new(false));
    let result = std::thread::scope(|scope| {
        let finished_done = Arc::clone(&done);
        let worker = scope.spawn(move || {
            let _finished = Finished(finished_done);
            work()
        });
        while !done.load(Ordering::Acquire) {
            // SAFETY: `mode` is a valid run-loop mode. The observers that the watcher registered
            // run inside this call.
            unsafe { CFRunLoopRunInMode(mode, WAIT_SECS, 0) };
        }
        worker.join()
    });
    SERVED.store(false, Ordering::Release);
    drop(keepalive);
    result.unwrap_or_else(|payload| panic::resume_unwind(payload))
}

/// Reports whether [`serve`] is running.
pub fn is_served() -> bool {
    SERVED.load(Ordering::Acquire)
}

/// Runs `work` on the main thread inside an autorelease pool, after the work that is already
/// queued there.
pub fn run(work: impl FnOnce() + Send + 'static) {
    DispatchQueue::main().exec_async(move || {
        autoreleasepool(|_| work());
    });
}

/// Ends the run loop of [`serve`] when the work is done, including when the work panics.
struct Finished(Arc<AtomicBool>);

impl Drop for Finished {
    fn drop(&mut self) {
        let done = Arc::clone(&self.0);
        // Setting `done` inside the main queue ensures every earlier queued operation, including
        // `Watcher::start` and `Watcher::stop`, has already run before `serve` exits its loop.
        run(move || {
            done.store(true, Ordering::Release);
            CFRunLoop::get_current().stop();
        });
    }
}

extern "C" fn never_fires(_timer: CFRunLoopTimerRef, _info: *mut std::ffi::c_void) {}
