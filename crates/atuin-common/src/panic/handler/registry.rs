use std::collections::BTreeMap;
use std::time::Duration;

use parking_lot::{Mutex, Once};

use super::{AtomicHandlerId, Handler, HandlerId};

/// The handlers to run if a panic aborts the process.
pub struct HandlerRegistry {
    next_id: AtomicHandlerId,
    pending: Mutex<BTreeMap<HandlerId, Handler>>,
    running: Mutex<()>,
}

impl HandlerRegistry {
    /// How long the handlers and the report of the panic can take, together.
    const HANDLERS_TIMEOUT: Duration = Duration::from_secs(2);

    /// The registry whose handlers run if a panic aborts the process.
    pub fn get() -> &'static Self {
        static REGISTRY: HandlerRegistry = HandlerRegistry::new();

        REGISTRY.install_hook();
        &REGISTRY
    }

    const fn new() -> Self {
        Self {
            next_id: AtomicHandlerId::new(),
            pending: parking_lot::const_mutex(BTreeMap::new()),
            running: parking_lot::const_mutex(()),
        }
    }

    /// Run the handlers before a panic is reported. Does nothing if panics unwind, because
    /// `Drop` does the work then.
    fn install_hook(&'static self) {
        static INSTALLED: Once = Once::new();

        if cfg!(panic = "abort") {
            INSTALLED.call_once(|| {
                let report = std::panic::take_hook();

                std::panic::set_hook(Box::new(move |info| {
                    // Abort even if the handlers don't run in time.
                    let _ = std::thread::Builder::new().spawn(|| {
                        std::thread::sleep(Self::HANDLERS_TIMEOUT);
                        std::process::abort();
                    });

                    self.run();
                    report(info);
                }));
            });
        }
    }

    pub fn attach(&self, handler: Handler) -> HandlerId {
        let id = self.next_id.fetch_increment();
        self.pending.lock().insert(id, handler);
        id
    }

    /// Returns `None` if the handler has already been run.
    pub fn detach(&self, id: HandlerId) -> Option<Handler> {
        self.pending.lock().remove(&id)
    }

    /// Runs each handler once, the newest first, as `Drop` would.
    fn run(&self) {
        let _running = self.running.lock();

        let end = self.next_id.load();
        let next = || {
            let mut pending = self.pending.lock();
            let newest = *pending.range(..end).next_back()?.0;
            pending.remove(&newest)
        };

        while let Some(handler) = next() {
            handler();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rstest::{fixture, rstest};

    use super::*;

    /// A registry that a handler can use too, apart from the process's.
    #[fixture]
    fn registry() -> &'static HandlerRegistry {
        Box::leak(Box::new(HandlerRegistry::new()))
    }

    /// The names of the handlers that ran, in order.
    #[derive(Clone, Default)]
    struct Ran(Arc<Mutex<Vec<&'static str>>>);

    impl Ran {
        fn handler(&self, name: &'static str) -> Handler {
            let ran = self.clone();
            Box::new(move || ran.0.lock().push(name))
        }
    }

    #[rstest]
    fn the_handlers_still_attached_run_once_newest_first(registry: &'static HandlerRegistry) {
        let ran = Ran::default();
        registry.attach(ran.handler("first"));
        let removed = registry.attach(ran.handler("removed"));
        registry.attach(ran.handler("last"));
        assert!(registry.detach(removed).is_some());

        registry.run();
        registry.run();

        assert_eq!(*ran.0.lock(), ["last", "first"]);
    }

    #[rstest]
    fn a_handler_can_attach_and_detach_others(registry: &'static HandlerRegistry) {
        let ran = Ran::default();
        registry.attach(ran.handler("oldest"));
        let removed = registry.attach(ran.handler("removed by the next one"));
        let newest = ran.handler("newest");
        registry.attach(Box::new(move || {
            registry.detach(removed);
            registry.attach(Box::new(|| panic!("attached during the run")));
            newest();
        }));

        registry.run();

        assert_eq!(*ran.0.lock(), ["newest", "oldest"]);
    }
}
