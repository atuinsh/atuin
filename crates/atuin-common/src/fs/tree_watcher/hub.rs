//! Debouncers that the [`TreeWatcher`](super::TreeWatcher)s of a process share.
//!
//! Each debouncer owns a platform watcher, which is one inotify instance on Linux. Linux limits
//! the instances of each user with `fs.inotify.max_user_instances`. A daemon runs a watcher per
//! agent, so on Linux the watchers that use the same debounce timeout share one [`Hub`]. The hub
//! watches the union of their roots, and it hands each watcher the events under its own root.
//!
//! The other platforms give each watcher a hub of its own. Their watchers have no such limit, and
//! sharing would cost events there. FSEvents restarts its one stream for every change to what it
//! watches, and `ReadDirectoryChangesW` starts a second watch of a path that it already watches.
//!
//! # Locks
//!
//! The registry lock ([`HUBS`]) guards only the map of hubs. A hub's [`State`] lock serializes
//! changes to what its debouncer watches. The debouncer's event thread takes the [`Routes`] lock
//! for every batch. Code that holds the state lock may take the routes lock, but it never calls
//! the debouncer while it holds the routes lock. The event thread therefore never waits for a
//! `watch` or an `unwatch` to finish.
//!
//! The event thread holds no [`Hub`], so the last [`Hub`] never drops on the event thread.
//!
//! # A backend that stops
//!
//! notify panics when a watcher's backend thread has died and the watcher is called. A hub catches
//! those panics and marks itself broken. A broken hub refuses new watchers, and [`register`] starts
//! a new hub in its place. The broken hub's watchers keep their scans until they drop.

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use notify::event::{EventKind, Flag, ModifyKind, RenameMode};
use notify::{Event, RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{
    DebounceEventResult, DebouncedEvent, Debouncer, NoCache, new_debouncer_opt,
};
use parking_lot::Mutex;

use crate::os::fs::FdIdentity;

/// Whether the watchers of a process share hubs, which only the inotify backend needs.
const SHARED: bool = cfg!(any(target_os = "linux", target_os = "android"));

/// The live hubs, by debounce timeout. A debouncer has one timeout, so watchers with different
/// timeouts can't share one.
static HUBS: Mutex<BTreeMap<Duration, Weak<Hub>>> = Mutex::new(BTreeMap::new());

/// Send the events under `root` to `tx` until the returned [`Registration`] drops. Only the
/// events in `root` itself count unless `recursive` is set.
///
/// A root that is the same directory as another root of the shared hub, under another path, gets
/// a hub of its own. inotify gives both paths one watch, which reports events under only one of
/// them.
pub(super) fn register(
    timeout: Duration,
    root: PathBuf,
    recursive: bool,
    tx: &flume::Sender<DebounceEventResult>,
) -> notify::Result<Registration> {
    if SHARED {
        if let Some(registration) = shared(timeout)?.register(root.clone(), recursive, tx)? {
            return Ok(registration);
        }
        tracing::debug!(root = %root.display(), "a tree watcher root aliases another root");
    }
    let registration = Arc::new(Hub::new(timeout)?).register(root, recursive, tx)?;
    Ok(registration.expect("a new hub has no roots to alias"))
}

/// The shared hub for `timeout`, started if no watcher uses one yet or if the one in use is
/// broken.
fn shared(timeout: Duration) -> notify::Result<Arc<Hub>> {
    let mut hubs = HUBS.lock();
    if let Some(hub) = hubs.get(&timeout).and_then(Weak::upgrade)
        && !hub.is_broken()
    {
        return Ok(hub);
    }
    hubs.retain(|_, hub| hub.strong_count() > 0);
    let hub = Arc::new(Hub::new(timeout)?);
    hubs.insert(timeout, Arc::downgrade(&hub));
    drop(hubs);
    Ok(hub)
}

/// One debouncer and the watchers it serves.
pub(super) struct Hub {
    state: Mutex<State>,
    routes: Arc<Mutex<Routes>>,
    /// Whether a call to the debouncer panicked, which means that its backend has stopped.
    broken: AtomicBool,
}

impl Hub {
    fn new(timeout: Duration) -> notify::Result<Self> {
        let routes = Arc::new(Mutex::new(Routes::default()));
        let debouncer = new_debouncer_opt::<_, RecommendedWatcher, _>(
            timeout,
            None,
            {
                let routes = Arc::clone(&routes);
                move |result: DebounceEventResult| routes.lock().dispatch(result)
            },
            NoCache,
            notify::Config::default(),
        )?;
        Ok(Self {
            state: Mutex::new(State {
                debouncer,
                roots: BTreeMap::new(),
                watched: BTreeMap::new(),
            }),
            routes,
            broken: AtomicBool::new(false),
        })
    }

    fn is_broken(&self) -> bool {
        self.broken.load(Ordering::Acquire)
    }

    /// Send the events under `root` to `tx`, as [`register`] does, or give `None` if `root` is the
    /// same directory as another of this hub's roots under another path.
    fn register(
        self: &Arc<Self>,
        root: PathBuf,
        recursive: bool,
        tx: &flume::Sender<DebounceEventResult>,
    ) -> notify::Result<Option<Registration>> {
        let identity = identity(&root);
        let mut state = self.state.lock();
        if identity.is_some()
            && state.roots.iter().any(|(path, refs)| *path != root && refs.identity == identity)
        {
            return Ok(None);
        }
        state.roots.entry(root.clone()).or_insert_with(|| Refs::new(identity)).add(recursive);
        let mut changes = Changes::default();
        let watched = state.sync(Some(&root), &self.broken, &mut changes);
        let id = if watched.is_ok() {
            Some(self.routes.lock().insert(Route {
                root: root.clone(),
                recursive,
                tx: tx.clone(),
            }))
        } else {
            state.release(&root, recursive);
            // A failed upgrade to recursive has unwatched the root for its other watchers.
            let _ = state.sync(None, &self.broken, &mut changes);
            None
        };
        drop(state);
        self.routes.lock().apply(&changes);
        watched?;
        Ok(id.map(|id| Registration {
            hub: Some(Arc::clone(self)),
            id,
            root,
            recursive,
        }))
    }

    fn unregister(&self, id: u64, root: &Path, recursive: bool) {
        let mut state = self.state.lock();
        self.routes.lock().remove(id);
        state.release(root, recursive);
        let mut changes = Changes::default();
        let _ = state.sync(None, &self.broken, &mut changes);
        drop(state);
        self.routes.lock().apply(&changes);
    }
}

/// Keeps a watcher's events coming from its [`Hub`]. Dropping it stops them, and stops watching
/// its root if no other watcher needs it.
pub(super) struct Registration {
    /// Always set until the registration drops.
    hub: Option<Arc<Hub>>,
    id: u64,
    root: PathBuf,
    recursive: bool,
}

impl Registration {
    /// The hub this registration routes from, to tell whether two watchers share one.
    #[cfg(test)]
    pub(super) fn hub(&self) -> &Arc<Hub> {
        self.hub.as_ref().expect("a live registration has a hub")
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let Some(hub) = self.hub.take() else {
            return;
        };
        // Dropping the last hub drops its watcher, which panics if the watcher's backend has
        // stopped. A panic here could abort the process, because the drop may run while another
        // panic unwinds.
        let _ = catch_unwind(AssertUnwindSafe(|| {
            hub.unregister(self.id, &self.root, self.recursive);
            drop(hub);
        }));
    }
}

/// How many watchers want a path watched, by mode, and which directory the path was when the
/// first of them registered it.
#[derive(Debug, Clone, Copy)]
struct Refs {
    recursive: usize,
    flat: usize,
    identity: Option<FdIdentity>,
}

impl Refs {
    const fn new(identity: Option<FdIdentity>) -> Self {
        Self {
            recursive: 0,
            flat: 0,
            identity,
        }
    }

    fn add(&mut self, recursive: bool) {
        if recursive {
            self.recursive += 1;
        } else {
            self.flat += 1;
        }
    }

    fn remove(&mut self, recursive: bool) {
        if recursive {
            self.recursive -= 1;
        } else {
            self.flat -= 1;
        }
    }

    const fn is_empty(self) -> bool {
        self.recursive == 0 && self.flat == 0
    }

    /// The strongest mode a watcher asks for.
    const fn mode(self) -> RecursiveMode {
        if self.recursive > 0 {
            RecursiveMode::Recursive
        } else {
            RecursiveMode::NonRecursive
        }
    }
}

/// The directory at `path`, where the platform can tell two paths of one directory apart.
fn identity(path: &Path) -> Option<FdIdentity> {
    #[cfg(unix)]
    {
        std::fs::metadata(path).ok().map(|meta| FdIdentity::from_metadata(&meta))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// What a change to a hub's watches means for its watchers.
#[derive(Default)]
struct Changes {
    /// The paths that the debouncer stopped watching. Events under them are lost until they are
    /// watched again, so their watchers need to scan.
    unwatched: Vec<PathBuf>,
    /// The paths that the debouncer failed to watch for watchers that were already registered,
    /// with the errors.
    failed: Vec<(PathBuf, notify::Error)>,
}

/// What a hub's debouncer watches, and why.
struct State {
    debouncer: Debouncer<RecommendedWatcher, NoCache>,
    /// The watchers' roots.
    roots: BTreeMap<PathBuf, Refs>,
    /// The paths the debouncer watches, and how.
    watched: BTreeMap<PathBuf, RecursiveMode>,
}

impl State {
    fn release(&mut self, root: &Path, recursive: bool) {
        if let Some(refs) = self.roots.get_mut(root) {
            refs.remove(recursive);
            if refs.is_empty() {
                self.roots.remove(root);
            }
        }
    }

    /// The paths to watch for [`roots`](Self::roots): each root with its strongest mode, except
    /// the roots that a recursive watch of another root already covers.
    fn wanted(&self) -> BTreeMap<PathBuf, RecursiveMode> {
        let covered = |path: &Path| {
            self.roots
                .iter()
                .any(|(other, refs)| other != path && refs.recursive > 0 && path.starts_with(other))
        };
        self.roots
            .iter()
            .filter(|(path, _)| !covered(path))
            .map(|(path, refs)| (path.clone(), refs.mode()))
            .collect()
    }

    /// Make the debouncer watch what [`wanted`](Self::wanted) says, and record in `changes` what
    /// the watchers need to hear about. A path that fails to be watched stays unwatched, and the
    /// next sync tries it again.
    ///
    /// With `fresh`, it also watches the wanted path that covers `fresh` again, because that
    /// path's directory may have been replaced since it was first watched. It fails if that watch
    /// fails, or if the hub is broken.
    fn sync(
        &mut self,
        fresh: Option<&Path>,
        broken: &AtomicBool,
        changes: &mut Changes,
    ) -> notify::Result<()> {
        if broken.load(Ordering::Acquire) {
            return Err(stopped());
        }
        let wanted = self.wanted();

        // Unwatching a path also drops the watches under it, which a recursive watch of an
        // ancestor may need. Every unwatch therefore goes first, and the watches after it put
        // back what an ancestor covers.
        let stale: Vec<PathBuf> = self
            .watched
            .iter()
            .filter(|(path, mode)| wanted.get(*path) != Some(mode))
            .map(|(path, _)| path.clone())
            .collect();
        for path in stale {
            self.watched.remove(&path);
            // The directory may be gone, and the watch with it.
            if let Err(e) = guarded(broken, || self.debouncer.unwatch(&path)) {
                tracing::debug!(?e, path = %path.display(), "unwatching a tree watcher root");
            }
            changes.unwatched.push(path);
        }

        let covering = fresh.and_then(|fresh| {
            wanted
                .iter()
                .find(|(path, mode)| {
                    *path == fresh
                        || (**mode == RecursiveMode::Recursive && fresh.starts_with(path))
                })
                .map(|(path, _)| path.clone())
        });
        let mut result = Ok(());
        for (path, mode) in wanted {
            let is_covering = covering.as_ref() == Some(&path);
            if !is_covering && self.watched.get(&path) == Some(&mode) {
                continue;
            }
            let Err(e) = guarded(broken, || self.debouncer.watch(&path, mode)) else {
                self.watched.insert(path, mode);
                continue;
            };
            if mode == RecursiveMode::Recursive && !broken.load(Ordering::Acquire) {
                // A recursive watch that fails partway keeps the watches that it added below
                // `path`. Unwatching `path` removes them, along with any older watch of `path`.
                let _ = guarded(broken, || self.debouncer.unwatch(&path));
                if self.watched.remove(&path).is_some() {
                    changes.unwatched.push(path.clone());
                }
            }
            if is_covering {
                result = Err(e);
            } else if path.exists() {
                changes.failed.push((path, e));
            } else {
                // Nothing is left to watch until a watcher registers the path again.
                tracing::debug!(?e, path = %path.display(), "watching a tree watcher root");
            }
        }
        result
    }
}

/// Run `call` on a debouncer, and mark the hub `broken` if it panics.
fn guarded<T>(broken: &AtomicBool, call: impl FnOnce() -> notify::Result<T>) -> notify::Result<T> {
    catch_unwind(AssertUnwindSafe(call)).unwrap_or_else(|_| {
        broken.store(true, Ordering::Release);
        Err(stopped())
    })
}

/// The error for a call to a hub whose backend has stopped.
fn stopped() -> notify::Error {
    notify::Error::generic("the file watcher's backend has stopped")
}

/// The watchers a hub's events go to.
#[derive(Default)]
struct Routes {
    next_id: u64,
    routes: BTreeMap<u64, Route>,
}

impl Routes {
    fn insert(&mut self, route: Route) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.routes.insert(id, route);
        id
    }

    fn remove(&mut self, id: u64) {
        self.routes.remove(&id);
    }

    /// Hand each watcher the events of `result` under its root. Errors, and events that say the
    /// backend lost track, go to every watcher.
    fn dispatch(&self, result: DebounceEventResult) {
        match result {
            Ok(batch) => {
                for route in self.routes.values() {
                    let mine: Vec<DebouncedEvent> =
                        batch.iter().filter_map(|event| route.scope(event)).collect();
                    if !mine.is_empty() {
                        let _ = route.tx.send(Ok(mine));
                    }
                }
            }
            Err(errors) => {
                for route in self.routes.values() {
                    let _ = route.tx.send(Err(errors.iter().map(copy_error).collect()));
                }
            }
        }
    }

    /// Tell each watcher whose root overlaps an unwatched path to scan its tree, and hand each
    /// watcher the errors of the failed paths that overlap its root.
    fn apply(&self, changes: &Changes) {
        for route in self.routes.values() {
            if changes.unwatched.iter().any(|path| route.overlaps(path)) {
                let rescan = Event::new(EventKind::Other).set_flag(Flag::Rescan);
                let _ = route.tx.send(Ok(vec![DebouncedEvent::new(rescan, Instant::now())]));
            }
            let errors: Vec<notify::Error> = changes
                .failed
                .iter()
                .filter(|(path, _)| route.overlaps(path))
                .map(|(_, e)| copy_error(e))
                .collect();
            if !errors.is_empty() {
                let _ = route.tx.send(Err(errors));
            }
        }
    }
}

/// One watcher's share of a hub's events.
struct Route {
    root: PathBuf,
    recursive: bool,
    tx: flume::Sender<DebounceEventResult>,
}

impl Route {
    fn covers(&self, path: &Path) -> bool {
        if self.recursive {
            path.starts_with(&self.root)
        } else {
            path == self.root || path.parent() == Some(self.root.as_path())
        }
    }

    /// Whether `path` and this route's root are the same, or one holds the other.
    fn overlaps(&self, path: &Path) -> bool {
        path.starts_with(&self.root) || self.root.starts_with(path)
    }

    /// The part of `event` under this route's root, if any.
    ///
    /// A rename from inside the root to outside it is a removal for this route, and one from
    /// outside to inside is a creation.
    fn scope(&self, event: &DebouncedEvent) -> Option<DebouncedEvent> {
        if event.need_rescan() {
            return Some(event.clone());
        }
        let inside: Vec<PathBuf> = event.paths.iter().filter(|p| self.covers(p)).cloned().collect();
        if inside.is_empty() {
            return None;
        }
        let mut scoped = event.clone();
        if inside.len() < event.paths.len() {
            if scoped.kind == EventKind::Modify(ModifyKind::Name(RenameMode::Both)) {
                let end = if event.paths.first() == inside.first() {
                    RenameMode::From
                } else {
                    RenameMode::To
                };
                scoped.kind = EventKind::Modify(ModifyKind::Name(end));
            }
            scoped.paths = inside;
        }
        Some(scoped)
    }
}

/// A copy of `error` for one of several watchers. An I/O error keeps its kind and message.
fn copy_error(error: &notify::Error) -> notify::Error {
    use notify::ErrorKind;
    let kind = match &error.kind {
        ErrorKind::Generic(message) => ErrorKind::Generic(message.clone()),
        ErrorKind::Io(e) => ErrorKind::Io(match e.raw_os_error() {
            Some(code) => std::io::Error::from_raw_os_error(code),
            None => std::io::Error::new(e.kind(), e.to_string()),
        }),
        ErrorKind::PathNotFound => ErrorKind::PathNotFound,
        ErrorKind::WatchNotFound => ErrorKind::WatchNotFound,
        ErrorKind::InvalidConfig(config) => ErrorKind::InvalidConfig(*config),
        ErrorKind::MaxFilesWatch => ErrorKind::MaxFilesWatch,
    };
    notify::Error::new(kind).set_paths(error.paths.clone())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use futures::{FutureExt as _, StreamExt as _};
    use rstest::{fixture, rstest};
    use tempfile::TempDir;

    use super::super::TreeWatcher;
    use super::super::tests::{found, nz};
    use super::*;
    use crate::path::PathBufExt as _;

    // Each test that compares hubs uses its own debounce timeout, so that no other test in the
    // process shares its hub.

    /// A temporary tree with the directories `a`, `a/sub/deep` and `b`.
    #[fixture]
    fn tree() -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("a").joined("sub").joined("deep")).unwrap();
        std::fs::create_dir(dir.path().join("b")).unwrap();
        dir
    }

    /// A watcher over `root` whose scans are too rare to find anything within a test, so that
    /// only events deliver files.
    fn watch(root: &Path, debounce_ms: u64, recursive: bool) -> TreeWatcher {
        TreeWatcher::builder()
            .recursive(recursive)
            .scan_interval(nz(Duration::from_secs(60)))
            .content_poll_interval(nz(Duration::from_secs(60)))
            .debounce_timeout(nz(Duration::from_millis(debounce_ms)))
            .watch(root)
            .unwrap()
    }

    /// The names of the next `count` files `watcher` yields.
    async fn names(watcher: &mut TreeWatcher, count: usize) -> BTreeSet<String> {
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut names = BTreeSet::new();
            while names.len() < count {
                let file = watcher.next().await.expect("the watcher never ends");
                names.insert(file.path().file_name().unwrap().to_string_lossy().into_owned());
            }
            names
        })
        .await
        .expect("files are yielded")
    }

    /// Fail if `watcher` has yielded a file it was not meant to.
    fn assert_quiet(watcher: &mut TreeWatcher) {
        if let Some(Some(file)) = watcher.next().now_or_never() {
            panic!("yielded {}", file.path().display());
        }
    }

    /// Wait until `ready` holds.
    async fn eventually(what: &str, mut ready: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !ready() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
    }

    /// The inotify instances of this process, by fd number, with the inodes that each watches.
    #[cfg(target_os = "linux")]
    fn inotify_instances() -> BTreeMap<String, String> {
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(Result::ok)
            .filter(|fd| {
                std::fs::read_link(fd.path())
                    .is_ok_and(|target| target == Path::new("anon_inode:inotify"))
            })
            .filter_map(|fd| {
                let fd = fd.file_name().to_string_lossy().into_owned();
                let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{fd}")).ok()?;
                Some((fd, info))
            })
            .collect()
    }

    /// The fds of the inotify instances that watch `dir`. Other tests may watch at the same time,
    /// but never the same directory.
    #[cfg(target_os = "linux")]
    fn instances_watching(dir: &Path) -> BTreeSet<String> {
        use std::os::unix::fs::MetadataExt as _;
        let ino = format!(" ino:{:x} ", std::fs::metadata(dir).unwrap().ino());
        inotify_instances()
            .into_iter()
            .filter(|(_, info)| info.contains(&ino))
            .map(|(fd, _)| fd)
            .collect()
    }

    #[cfg(target_os = "linux")]
    #[rstest]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn watchers_share_one_inotify_instance(tree: TempDir) {
        let (a, b) = (tree.path().join("a"), tree.path().join("b"));
        let mut on_a = watch(&a, 31, false);
        let mut on_b = watch(&b, 31, false);

        assert!(Arc::ptr_eq(on_a.hub(), on_b.hub()));
        let watching_a = instances_watching(&a);
        assert_eq!(watching_a.len(), 1, "instances watching a: {watching_a:?}");
        assert_eq!(watching_a, instances_watching(&b));

        std::fs::write(a.join("x.log"), b"x").unwrap();
        std::fs::write(b.join("y.log"), b"y").unwrap();
        found(&mut on_a, "x.log").await;
        found(&mut on_b, "y.log").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_quiet(&mut on_a);
        assert_quiet(&mut on_b);
    }

    // `a` is watched recursively and flat, and `a/sub` recursively inside it.
    #[rstest]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn overlapping_roots_each_get_their_files(tree: TempDir) {
        let a = tree.path().join("a");
        let sub = a.join("sub");
        let mut whole = watch(&a, 37, true);
        let mut flat = watch(&a, 37, false);
        let mut nested = watch(&sub, 37, true);

        std::fs::write(a.join("top.log"), b"x").unwrap();
        std::fs::write(sub.join("mid.log"), b"x").unwrap();
        std::fs::write(sub.join("deep").joined("low.log"), b"x").unwrap();

        assert_eq!(
            names(&mut whole, 3).await,
            ["low.log", "mid.log", "top.log"].map(String::from).into()
        );
        assert_eq!(names(&mut nested, 2).await, ["low.log", "mid.log"].map(String::from).into());
        found(&mut flat, "top.log").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_quiet(&mut whole);
        assert_quiet(&mut flat);
        assert_quiet(&mut nested);
    }

    /// Dropping one of two overlapping watchers leaves the other one's events coming. The file is
    /// written after the drop, so the scan that the drop asks for cannot be what finds it.
    #[rstest]
    #[case::nested_recursive_root(true, "sub/deep")]
    #[case::recursive_twin_of_a_flat_root(false, "")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_an_overlapping_watcher_keeps_the_other_watching(
        tree: TempDir,
        #[case] keep_recursive: bool,
        #[case] under: &str,
    ) {
        let a = tree.path().join("a");
        let dropped_root = if keep_recursive {
            a.join("sub")
        } else {
            a.clone()
        };
        let mut kept = watch(&a, 41, keep_recursive);
        drop(watch(&dropped_root, 41, true));
        // Let the scan that the drop asked for pass, which yields nothing in an empty tree.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_quiet(&mut kept);

        std::fs::write(a.join(under).joined("later.log"), b"x").unwrap();
        found(&mut kept, "later.log").await;
    }

    #[cfg(target_os = "linux")]
    #[rstest]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_last_watcher_to_drop_closes_the_instance(tree: TempDir) {
        let (a, b) = (tree.path().join("a"), tree.path().join("b"));
        let on_a = watch(&a, 43, true);
        let mut on_b = watch(&b, 43, true);
        let hub = Arc::downgrade(on_b.hub());
        let fd = instances_watching(&b).pop_first().expect("an instance watches b");

        drop(on_a);
        assert!(instances_watching(&a).is_empty(), "a is still watched");
        std::fs::write(b.join("z.log"), b"z").unwrap();
        found(&mut on_b, "z.log").await;

        drop(on_b);
        assert!(hub.upgrade().is_none(), "the hub outlived its watchers");
        // The backend closes the instance on its own thread, after the hub drops.
        eventually("the instance to close", || !inotify_instances().contains_key(&fd)).await;
    }

    /// A recursive watch that fails partway leaves no watches behind in the shared instance. A
    /// directory that the user can't read fails the walk after the root's watch is in place.
    #[cfg(target_os = "linux")]
    #[rstest]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_recursive_watch_leaves_no_watches(tree: TempDir) {
        use std::os::unix::fs::PermissionsExt as _;

        let (a, b) = (tree.path().join("a"), tree.path().join("b"));
        let locked = a.join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read_dir(&locked).is_ok() {
            // Root reads every directory.
            return;
        }
        let on_b = watch(&b, 73, true);

        let failed =
            TreeWatcher::builder().debounce_timeout(nz(Duration::from_millis(73))).watch(&a);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(failed.is_err());
        assert_eq!(instances_watching(&b).len(), 1);
        assert!(instances_watching(&a).is_empty(), "a is still watched");
        assert!(instances_watching(&a.join("sub")).is_empty(), "a/sub is still watched");
        drop(on_b);
    }

    #[rstest]
    #[case::same_timeout(47, 47, true)]
    #[case::different_timeouts(53, 59, false)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn watchers_share_a_hub_by_debounce_timeout(
        tree: TempDir,
        #[case] a_ms: u64,
        #[case] b_ms: u64,
        #[case] shared: bool,
    ) {
        let on_a = watch(&tree.path().join("a"), a_ms, true);
        let on_b = watch(&tree.path().join("b"), b_ms, true);
        assert_eq!(Arc::ptr_eq(on_a.hub(), on_b.hub()), shared && SHARED);
    }

    /// A broken hub takes no new watchers, and the watchers of its replacement get their events.
    #[rstest]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_broken_hub_is_replaced(tree: TempDir) {
        let (a, b) = (tree.path().join("a"), tree.path().join("b"));
        let old = watch(&a, 67, true);
        old.hub().broken.store(true, Ordering::Release);
        let mut new = watch(&b, 67, true);
        assert!(!Arc::ptr_eq(old.hub(), new.hub()));

        drop(old);
        std::fs::write(b.join("fresh.log"), b"x").unwrap();
        found(&mut new, "fresh.log").await;
    }

    /// inotify gives two paths of one directory a single watch, so a second path of a root gets a
    /// hub of its own. The same path again shares the hub.
    #[cfg(unix)]
    #[rstest]
    fn a_second_path_of_a_root_is_refused(tree: TempDir) {
        let a = tree.path().join("a");
        let link = tree.path().join("link");
        std::os::unix::fs::symlink(&a, &link).unwrap();
        let hub = Arc::new(Hub::new(Duration::from_millis(71)).unwrap());
        let (tx, _rx) = flume::unbounded();

        let first = hub.register(a.clone(), true, &tx).unwrap();
        assert!(first.is_some());
        assert!(hub.register(link, true, &tx).unwrap().is_none());
        assert!(hub.register(a, false, &tx).unwrap().is_some());
    }

    /// A root removed from disk drops out of the hub without hurting its other watchers, and a
    /// watcher of the directory made again in its place gets its events.
    #[rstest]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_root_removed_from_disk_can_be_watched_again(tree: TempDir) {
        let (a, b) = (tree.path().join("a"), tree.path().join("b"));
        let gone = watch(&a, 61, true);
        let mut kept = watch(&b, 61, true);
        let twin = watch(&a, 61, true);

        std::fs::remove_dir_all(&a).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(gone);
        std::fs::create_dir(&a).unwrap();
        // The old watch of `a` died with the directory, and this watcher brings it back.
        let mut again = watch(&a, 61, true);
        drop(twin);

        std::fs::write(a.join("new.log"), b"x").unwrap();
        std::fs::write(b.join("still.log"), b"x").unwrap();
        found(&mut again, "new.log").await;
        found(&mut kept, "still.log").await;
    }

    fn event(kind: EventKind, paths: &[&str]) -> DebouncedEvent {
        let mut event = Event::new(kind);
        event.paths = paths.iter().map(PathBuf::from).collect();
        DebouncedEvent::new(event, Instant::now())
    }

    const BOTH: EventKind = EventKind::Modify(ModifyKind::Name(RenameMode::Both));
    const FROM: EventKind = EventKind::Modify(ModifyKind::Name(RenameMode::From));
    const TO: EventKind = EventKind::Modify(ModifyKind::Name(RenameMode::To));
    const CREATE: EventKind = EventKind::Create(notify::event::CreateKind::File);

    #[rstest]
    #[case::inside(true, CREATE, &["/r/f"], Some((CREATE, &["/r/f"][..])))]
    #[case::the_root(false, CREATE, &["/r"], Some((CREATE, &["/r"][..])))]
    #[case::outside(true, CREATE, &["/rr/f"], None)]
    #[case::nested_in_recursive(true, CREATE, &["/r/d/f"], Some((CREATE, &["/r/d/f"][..])))]
    #[case::nested_in_flat(false, CREATE, &["/r/d/f"], None)]
    #[case::rename_within(true, BOTH, &["/r/a", "/r/b"], Some((BOTH, &["/r/a", "/r/b"][..])))]
    #[case::rename_out(true, BOTH, &["/r/a", "/x/b"], Some((FROM, &["/r/a"][..])))]
    #[case::rename_in(true, BOTH, &["/x/a", "/r/b"], Some((TO, &["/r/b"][..])))]
    #[case::rename_elsewhere(true, BOTH, &["/x/a", "/x/b"], None)]
    fn route_scopes_events_to_its_root(
        #[case] recursive: bool,
        #[case] kind: EventKind,
        #[case] paths: &[&str],
        #[case] want: Option<(EventKind, &[&str])>,
    ) {
        let (tx, _rx) = flume::unbounded();
        let route = Route {
            root: PathBuf::from("/r"),
            recursive,
            tx,
        };
        let scoped = route.scope(&event(kind, paths)).map(|e| (e.kind, e.paths.clone()));
        let want = want.map(|(kind, paths)| (kind, paths.iter().map(PathBuf::from).collect()));
        assert_eq!(scoped, want);
    }

    /// A change to the watches reaches the watchers whose roots overlap the changed paths.
    #[rstest]
    fn changes_reach_the_overlapping_routes() {
        let mut routes = Routes::default();
        let receivers: Vec<_> = ["/r", "/r/sub", "/s"]
            .into_iter()
            .map(|root| {
                let (tx, rx) = flume::unbounded();
                routes.insert(Route {
                    root: PathBuf::from(root),
                    recursive: true,
                    tx,
                });
                rx
            })
            .collect();

        routes.apply(&Changes {
            unwatched: vec![PathBuf::from("/r/sub")],
            failed: vec![(
                PathBuf::from("/r"),
                notify::Error::new(notify::ErrorKind::MaxFilesWatch),
            )],
        });

        for rx in &receivers[..2] {
            assert!(rx.try_recv().unwrap().unwrap()[0].need_rescan());
            let errors = rx.try_recv().unwrap().unwrap_err();
            assert!(matches!(errors[0].kind, notify::ErrorKind::MaxFilesWatch));
        }
        assert!(receivers[2].try_recv().is_err());
    }

    #[rstest]
    fn rescans_and_errors_reach_every_route() {
        let mut routes = Routes::default();
        let receivers: Vec<_> = ["/r", "/s"]
            .into_iter()
            .map(|root| {
                let (tx, rx) = flume::unbounded();
                routes.insert(Route {
                    root: PathBuf::from(root),
                    recursive: true,
                    tx,
                });
                rx
            })
            .collect();

        let rescan = Event::new(EventKind::Other).set_flag(Flag::Rescan);
        routes.dispatch(Ok(vec![DebouncedEvent::new(rescan, Instant::now())]));
        routes.dispatch(Err(vec![notify::Error::new(notify::ErrorKind::MaxFilesWatch)]));

        for rx in receivers {
            let batch = rx.try_recv().unwrap().unwrap();
            assert!(batch[0].need_rescan());
            let errors = rx.try_recv().unwrap().unwrap_err();
            assert!(matches!(errors[0].kind, notify::ErrorKind::MaxFilesWatch));
        }
    }
}
