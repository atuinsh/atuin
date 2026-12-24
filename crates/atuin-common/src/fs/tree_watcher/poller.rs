use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use notify::event::{AccessKind, AccessMode, EventKind, ModifyKind, RenameMode};
use notify_debouncer_full::{DebounceEventResult as NotifyEventResult, DebouncedEvent};
use tokio::time::MissedTickBehavior;

use super::PathFingerprint;
use super::stat::StatPoller;
use super::tracker::FileTracker;
use super::walk::WalkPoller;
use crate::time::NonZeroDuration;

/// Drives a [`FileTracker`] on a background task: reconciles it against a periodic full scan,
/// re-stats recently written files on a shorter poll, and applies debounced filesystem events as
/// they arrive.
pub struct TreeWatcherPoller<F> {
    walk: WalkPoller,
    stat: StatPoller,
    tracker: FileTracker<F>,
}

impl<F> TreeWatcherPoller<F>
where
    F: Fn(&Path) -> bool + Send + 'static,
{
    pub fn new(walk: WalkPoller, stat: StatPoller, tracker: FileTracker<F>) -> Self {
        Self {
            walk,
            stat,
            tracker,
        }
    }

    pub async fn run(
        mut self,
        events: Option<flume::Receiver<NotifyEventResult>>,
        scan_interval: NonZeroDuration,
        content_poll_interval: NonZeroDuration,
    ) {
        self.walk.poll(&mut self.tracker).await;

        let mut scan_tick = tokio::time::interval(scan_interval.get());
        scan_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        scan_tick.tick().await;
        let mut poll_tick = tokio::time::interval(content_poll_interval.get());
        poll_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        poll_tick.tick().await;

        if let Some(events) = events {
            loop {
                tokio::select! {
                    _ = scan_tick.tick() => self.walk.poll(&mut self.tracker).await,
                    _ = poll_tick.tick() => self.stat.poll(&mut self.tracker).await,
                    received = events.recv_async() => match received {
                        Ok(Ok(batch)) => self.apply_batch(batch).await,
                        Ok(Err(errors)) => tracing::warn!(?errors, "tree watcher backend error"),
                        Err(flume::RecvError::Disconnected) => break,
                    }
                }
            }
            tracing::warn!(root = ?self.walk.root(), "filesystem notifications stopped, polling the tree");
        }

        // A full scan also checks the contents of tracked files. Keep only the faster timer.
        let mut tick = if scan_interval <= content_poll_interval {
            scan_tick
        } else {
            poll_tick
        };
        loop {
            tick.tick().await;
            self.walk.poll(&mut self.tracker).await;
        }
    }

    async fn apply_batch(&mut self, batch: Vec<DebouncedEvent>) {
        let mut force_scan = false;
        let mut pending = Vec::new();
        for debounced in batch {
            if debounced.need_rescan() {
                force_scan = true;
            } else {
                pending.push(debounced.event);
            }
        }
        self.apply(&pending).await;
        if force_scan {
            self.walk.poll(&mut self.tracker).await;
        }
    }

    /// Bring the tracker in line with a batch of filesystem events, and with what is in any
    /// directory they created.
    async fn apply(&mut self, events: &[notify::Event]) {
        if events.is_empty() {
            return;
        }
        let kinds = Self::resolve_kinds(&self.stat, events).await;
        for event in events {
            self.observe_event(event, &kinds);
        }
        self.walk.discover(Self::appeared_dirs(events, &kinds), &mut self.tracker).await;
    }

    /// The directories `events` say appeared (created, or moved in) that are still there. Of a
    /// rename with both ends, only where it went: a case-only rename on a case-insensitive
    /// filesystem leaves the old name resolving to the same directory, which would be walked
    /// again under it.
    fn appeared_dirs(
        events: &[notify::Event],
        kinds: &HashMap<Arc<Path>, PathFingerprint>,
    ) -> Vec<Arc<Path>> {
        events
            .iter()
            .flat_map(|event| match event.kind {
                EventKind::Create(_)
                | EventKind::Modify(ModifyKind::Name(
                    RenameMode::To | RenameMode::Any | RenameMode::Other,
                )) => event.paths.as_slice(),
                EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => {
                    event.paths.get(1..).unwrap_or_default()
                }
                _ => &[],
            })
            .filter_map(|path| kinds.get_key_value(path.as_path()))
            .filter(|(_, fingerprint)| matches!(fingerprint, PathFingerprint::Dir))
            .map(|(path, _)| Arc::clone(path))
            .collect()
    }

    /// Stat every path referenced by `events`, keeping only the ones that still exist.
    async fn resolve_kinds<'a>(
        stat: &StatPoller,
        events: impl IntoIterator<Item = &'a notify::Event>,
    ) -> HashMap<Arc<Path>, PathFingerprint> {
        let paths: Vec<Arc<Path>> = events
            .into_iter()
            .flat_map(|event| event.paths.iter().map(|p| Arc::from(p.as_path())))
            .collect();
        stat.stat(paths).await
    }

    fn observe_path(&mut self, path: &Path, kinds: &HashMap<Arc<Path>, PathFingerprint>) {
        let Some((key, &fingerprint)) = kinds.get_key_value(path) else {
            return;
        };
        self.tracker.observe_fingerprint(Arc::clone(key), fingerprint);
    }

    fn observe_event(
        &mut self,
        event: &notify::Event,
        kinds: &HashMap<Arc<Path>, PathFingerprint>,
    ) {
        match &event.kind {
            EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(RenameMode::To)) => {
                for path in &event.paths {
                    self.observe_path(path, kinds);
                }
            }
            // `observe_path` tells a new node from a changed one. A content event for a path that
            // no longer stats is the only trace of a young file's removal on macOS: FSEvents
            // reports it with sticky `Created`+`Removed` flags, which the debouncer cancels out.
            EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Metadata(_) | ModifyKind::Any)
            | EventKind::Access(AccessKind::Close(AccessMode::Write)) => {
                for path in &event.paths {
                    // The root is watched, not tracked.
                    if path.as_path() == self.walk.root() {
                        continue;
                    }
                    if kinds.contains_key(path.as_path()) {
                        self.observe_path(path, kinds);
                    } else {
                        self.tracker.forget_tree(path);
                    }
                }
            }
            EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(RenameMode::From)) => {
                for path in &event.paths {
                    self.tracker.forget_tree(path);
                }
            }
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => {
                if let [from, to] = event.paths.as_slice() {
                    self.tracker.forget_tree(from);
                    self.observe_path(to, kinds);
                }
            }
            EventKind::Modify(ModifyKind::Name(RenameMode::Any | RenameMode::Other)) => {
                // TODO(markovejnovic): on a case-insensitive filesystem (e.g. macOS APFS), a
                // case-only rename (`a.log` -> `A.log`) leaves duplicate entries:
                // `symlink_metadata` on the stale-case name still succeeds, so we keep it while
                // also observing the new name, and the two byte-distinct keys coexist until the
                // next complete scan prunes the stale one. Fix later by reconciling the renamed
                // parent dir, or case-folding keys on case-insensitive platforms.
                for path in &event.paths {
                    if kinds.contains_key(path.as_path()) {
                        self.observe_path(path, kinds);
                    } else {
                        self.tracker.forget_tree(path);
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::num::NonZeroUsize;
    use std::path::PathBuf;
    use std::time::Duration;

    use notify::event::{DataChange, MetadataKind};
    use rstest::rstest;

    use super::*;
    use crate::fs::tree_watcher::{ContentMark, FileKind, WatchedFile};
    #[cfg(unix)]
    use crate::os::fs::FdIdentity;
    use crate::sync::BlockingPool;

    fn poller()
    -> (TreeWatcherPoller<impl Fn(&Path) -> bool + Send + 'static>, flume::Receiver<WatchedFile>)
    {
        poller_at(Path::new("/r"))
    }

    fn poller_at(
        root: &Path,
    ) -> (TreeWatcherPoller<impl Fn(&Path) -> bool + Send + 'static>, flume::Receiver<WatchedFile>)
    {
        let pool = BlockingPool::new(NonZeroUsize::MIN);
        let (found, files) = flume::unbounded();
        let poller = TreeWatcherPoller::new(
            WalkPoller::new(pool.clone(), root.to_owned(), true),
            StatPoller::new(pool, Duration::ZERO),
            FileTracker::new(|_: &Path| true, found),
        );
        (poller, files)
    }

    #[rstest]
    #[tokio::test]
    async fn scans_continue_after_the_event_channel_closes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("first"), b"x").unwrap();
        let (poller, files) = poller_at(dir.path());
        let (tx, events) = flume::unbounded();
        let scan = NonZeroDuration::new(Duration::from_secs(30)).unwrap();
        let poll = NonZeroDuration::new(Duration::from_millis(50)).unwrap();
        let task = tokio::spawn(poller.run(Some(events), scan, poll));

        let next = || tokio::time::timeout(Duration::from_secs(5), files.recv_async());
        assert!(next().await.unwrap().unwrap().path().ends_with("first"));
        drop(tx);
        std::fs::write(dir.path().join("second"), b"x").unwrap();
        assert!(next().await.unwrap().unwrap().path().ends_with("second"));
        task.abort();
    }

    fn ap(path: &str) -> Arc<Path> {
        Arc::from(Path::new(path))
    }

    fn event(kind: EventKind, paths: Vec<PathBuf>) -> notify::Event {
        notify::Event {
            kind,
            paths,
            attrs: notify::event::EventAttributes::new(),
        }
    }

    /// A regular-file mark distinguished by size alone.
    fn mark(size: u64) -> ContentMark {
        ContentMark {
            size,
            modified: None,
            #[cfg(unix)]
            identity: FdIdentity::from_raw(0, 0),
        }
    }

    /// What a stat of a node of `kind` reports: regular files always carry a mark.
    fn fingerprint(kind: FileKind) -> PathFingerprint {
        match kind {
            FileKind::File => PathFingerprint::File(mark(0)),
            FileKind::Dir => PathFingerprint::Dir,
            FileKind::Symlink => PathFingerprint::Symlink,
            FileKind::Other => PathFingerprint::Other,
        }
    }

    fn kinds_map<const N: usize>(
        entries: [(&str, FileKind); N],
    ) -> HashMap<Arc<Path>, PathFingerprint> {
        entries.into_iter().map(|(p, k)| (ap(p), fingerprint(k))).collect()
    }

    fn marked_map<const N: usize>(
        entries: [(&str, u64); N],
    ) -> HashMap<Arc<Path>, PathFingerprint> {
        entries.into_iter().map(|(p, size)| (ap(p), PathFingerprint::File(mark(size)))).collect()
    }

    /// The paths of `files` whose stat has closed: the watcher stopped tracking them.
    fn gone(files: &[WatchedFile]) -> HashSet<Arc<Path>> {
        files
            .iter()
            .filter(|file| file.stat.has_changed().is_err())
            .map(|file| Arc::clone(&file.path))
            .collect()
    }

    #[rstest]
    #[case(true, 1)]
    #[case(false, 0)]
    fn observe_create_event_observes_only_existing(#[case] exists: bool, #[case] yielded: usize) {
        let (mut poller, found) = poller();
        let kinds = if exists {
            kinds_map([("/r/a", FileKind::File)])
        } else {
            HashMap::new()
        };
        let ev =
            event(EventKind::Create(notify::event::CreateKind::Any), vec![PathBuf::from("/r/a")]);
        poller.observe_event(&ev, &kinds);
        assert_eq!(poller.tracker.contains(Path::new("/r/a")), exists);
        assert_eq!(found.len(), yielded);
    }

    /// A directory created with a file already in it -- written before the backend began watching
    /// the directory, so no event of its own says so -- yields the file at once, not at the next
    /// full scan. So does one nested deeper, and one in a directory moved in. A rename with both
    /// ends walks only where it went, even while the old name still resolves (a case-only rename
    /// on a case-insensitive filesystem), so no file is yielded under a name it no longer has.
    #[rstest]
    #[case::created(EventKind::Create(notify::event::CreateKind::Folder))]
    #[case::moved_in(EventKind::Modify(ModifyKind::Name(RenameMode::To)))]
    #[case::renamed(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))]
    #[tokio::test]
    async fn a_new_directory_yields_the_files_already_in_it(#[case] kind: EventKind) {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("project");
        std::fs::create_dir_all(dir.join("nested")).unwrap();
        for file in [dir.join("a.jsonl"), dir.join("nested/b.jsonl")] {
            std::fs::write(file, "{}\n").unwrap();
        }
        // Where a rename came from, still there: a stand-in for the old name of a case-only one.
        let old = root.path().join("old");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("c.jsonl"), "{}\n").unwrap();
        let (mut poller, files) = poller_at(root.path());

        let paths = match kind {
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => vec![old, dir.clone()],
            _ => vec![dir.clone()],
        };
        poller.apply(&[event(kind, paths)]).await;

        let yielded: HashSet<PathBuf> = files.drain().map(|f| f.path().to_owned()).collect();
        let want = HashSet::from([dir.join("a.jsonl"), dir.join("nested/b.jsonl")]);
        assert_eq!(yielded, want);
    }

    #[rstest]
    fn observe_remove_event_forgets() {
        let (mut poller, found) = poller();
        poller.tracker.observe_fingerprint(ap("/r/a"), PathFingerprint::File(mark(1)));
        let ev =
            event(EventKind::Remove(notify::event::RemoveKind::Any), vec![PathBuf::from("/r/a")]);
        poller.observe_event(&ev, &HashMap::new());
        assert!(!poller.tracker.contains(Path::new("/r/a")));
        let files: Vec<WatchedFile> = found.drain().collect();
        assert_eq!(gone(&files), std::iter::once(ap("/r/a")).collect());
    }

    #[rstest]
    fn observe_rename_both_moves_the_file() {
        let (mut poller, _found) = poller();
        poller.tracker.observe_fingerprint(ap("/r/from"), PathFingerprint::File(mark(1)));
        let kinds = kinds_map([("/r/to", FileKind::File)]);
        let ev = event(EventKind::Modify(ModifyKind::Name(RenameMode::Both)), vec![
            PathBuf::from("/r/from"),
            PathBuf::from("/r/to"),
        ]);
        poller.observe_event(&ev, &kinds);
        assert!(!poller.tracker.contains(Path::new("/r/from")));
        assert!(poller.tracker.contains(Path::new("/r/to")));
    }

    #[rstest]
    fn observe_rename_any_observes_moved_in_file() {
        let (mut poller, found) = poller();
        let kinds = kinds_map([("/r/a", FileKind::File)]);
        let ev = event(EventKind::Modify(ModifyKind::Name(RenameMode::Any)), vec![PathBuf::from(
            "/r/a",
        )]);
        poller.observe_event(&ev, &kinds);
        assert!(poller.tracker.contains(Path::new("/r/a")));
        assert_eq!(found.len(), 1);
    }

    #[rstest]
    fn observe_rename_any_forgets_moved_out_file() {
        let (mut poller, found) = poller();
        poller.tracker.observe_fingerprint(ap("/r/a"), PathFingerprint::File(mark(1)));
        let ev = event(EventKind::Modify(ModifyKind::Name(RenameMode::Any)), vec![PathBuf::from(
            "/r/a",
        )]);
        poller.observe_event(&ev, &HashMap::new());
        assert!(!poller.tracker.contains(Path::new("/r/a")));
        let files: Vec<WatchedFile> = found.drain().collect();
        assert_eq!(gone(&files), std::iter::once(ap("/r/a")).collect());
    }

    #[rstest]
    #[case::data(EventKind::Modify(ModifyKind::Data(DataChange::Any)))]
    #[case::metadata(EventKind::Modify(ModifyKind::Metadata(MetadataKind::WriteTime)))]
    #[case::any(EventKind::Modify(ModifyKind::Any))]
    #[case::close_write(EventKind::Access(AccessKind::Close(AccessMode::Write)))]
    fn observe_content_event_signals_change(#[case] kind: EventKind) {
        let (mut poller, found) = poller();
        poller.tracker.observe_fingerprint(ap("/r/a"), PathFingerprint::File(mark(1)));
        let ev = event(kind, vec![PathBuf::from("/r/a")]);
        poller.observe_event(&ev, &marked_map([("/r/a", 2)]));
        let mut files: Vec<WatchedFile> = found.drain().collect();
        assert_eq!(files.len(), 1);
        let mut stat = files.pop().unwrap().stat;
        assert!(stat.has_changed().unwrap());
        let seen = *stat.borrow_and_update();
        assert_eq!(seen.size(), 2);
    }

    // The root is watched, not tracked: its own metadata changes must not offer it as a node.
    #[rstest]
    fn observe_content_event_ignores_the_root() {
        let (mut poller, found) = poller();
        let ev = event(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Permissions)), vec![
            PathBuf::from("/r"),
        ]);
        poller.observe_event(&ev, &kinds_map([("/r", FileKind::Dir)]));
        assert!(!poller.tracker.contains(Path::new("/r")));
        assert!(found.is_empty());
    }

    // FSEvents reports a young file's removal as `Create`+`Remove` (sticky flags), which the
    // debouncer cancels out, leaving only a content event for the now-missing path.
    #[rstest]
    #[case::data(EventKind::Modify(ModifyKind::Data(DataChange::Any)))]
    #[case::metadata(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Extended)))]
    fn observe_content_event_forgets_vanished_file(#[case] kind: EventKind) {
        let (mut poller, found) = poller();
        poller.tracker.observe_fingerprint(ap("/r/a"), PathFingerprint::File(mark(1)));
        let ev = event(kind, vec![PathBuf::from("/r/a")]);
        poller.observe_event(&ev, &HashMap::new());
        assert!(!poller.tracker.contains(Path::new("/r/a")));
        let files: Vec<WatchedFile> = found.drain().collect();
        assert_eq!(gone(&files), std::iter::once(ap("/r/a")).collect());
        assert_eq!(files[0].stat.borrow().size(), 1, "a vanished file is not a change");
    }
}
