use std::path::Path;
use std::time::Duration;

use notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{Config, DebounceEventResult, Debouncer, NoCache, new_debouncer_opt};

pub(super) type TreeDebouncer = Debouncer<RecommendedWatcher, NoCache>;
pub(super) type Notifications = (TreeDebouncer, flume::Receiver<DebounceEventResult>);

pub(super) fn watch(
    root: &Path,
    mode: RecursiveMode,
    timeout: Duration,
) -> notify::Result<Notifications> {
    let (tx, rx) = flume::unbounded();
    let mut debouncer = new_debouncer_opt::<_, RecommendedWatcher, _>(
        Config::default().with_timeout(timeout),
        move |result: DebounceEventResult| {
            let _ = tx.send(result);
        },
        NoCache,
    )?;
    debouncer.watch(root, mode)?;
    Ok((debouncer, rx))
}
