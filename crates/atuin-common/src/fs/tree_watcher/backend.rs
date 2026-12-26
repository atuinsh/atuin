use std::path::Path;
use std::time::Duration;

use notify::{Config, EventHandler, RecommendedWatcher, RecursiveMode, Watcher, WatcherKind};
use notify_debouncer_full::{DebounceEventResult, Debouncer, NoCache, new_debouncer_opt};

pub(super) type TreeDebouncer = Debouncer<Backend, NoCache>;
pub(super) type Notifications = (TreeDebouncer, flume::Receiver<DebounceEventResult>);

pub(super) fn watch(
    root: &Path,
    mode: RecursiveMode,
    timeout: Duration,
) -> notify::Result<Notifications> {
    let (tx, rx) = flume::unbounded();
    let mut debouncer = new_debouncer_opt::<_, Backend, _>(
        timeout,
        None,
        move |result: DebounceEventResult| {
            let _ = tx.send(result);
        },
        NoCache,
        Config::default(),
    )?;
    debouncer.watch(root, mode)?;
    Ok((debouncer, rx))
}

// notify-debouncer-full 0.7 starts its thread before calling Watcher::new. If new returns an
// error, there is no guard to stop that thread. Report the error at watch time so the guard
// gets dropped even when the system has run out of inotify instances.
pub(super) struct Backend(notify::Result<RecommendedWatcher>);

impl Backend {
    fn watcher(&mut self) -> notify::Result<&mut RecommendedWatcher> {
        self.0.as_mut().map_err(|error| notify::Error::generic(&error.to_string()))
    }
}

impl Watcher for Backend {
    fn new<F: EventHandler>(handler: F, config: Config) -> notify::Result<Self> {
        Ok(Self(RecommendedWatcher::new(handler, config)))
    }

    fn watch(&mut self, path: &Path, mode: RecursiveMode) -> notify::Result<()> {
        self.watcher()?.watch(path, mode)
    }

    fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
        self.watcher()?.unwatch(path)
    }

    fn kind() -> WatcherKind {
        RecommendedWatcher::kind()
    }
}
