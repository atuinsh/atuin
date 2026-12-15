//! The watch on Unix systems with Wayland or X11, where the compositor or X server of each
//! session creates a display socket.

use std::collections::HashSet;
use std::fs::Metadata;
use std::os::unix::fs::MetadataExt as _;
use std::sync::Arc;
use std::time::Duration;

use atuin_common::os::unix::display::DisplayDirs;
use futures::future::BoxFuture;
use tracing::info;

use super::{DesktopWait, HintPolicy, MarkAction, POLL, SessionWatch};

/// Identifies a display socket inode across scans without depending on wall-clock comparisons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct SocketId {
    dev: u64,
    ino: u64,
    ctime: i64,
    ctime_nsec: i64,
}

impl SocketId {
    fn of(metadata: &Metadata) -> Self {
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
            ctime: metadata.ctime(),
            ctime_nsec: metadata.ctime_nsec(),
        }
    }
}

/// Scans `dirs` for display sockets belonging to `uid` on Tokio's blocking pool.
async fn snapshot_sockets(dirs: &Arc<DisplayDirs>, uid: u32) -> HashSet<SocketId> {
    let dirs = Arc::clone(dirs);
    tokio::task::spawn_blocking(move || {
        dirs.sockets_for(uid).map(|meta| SocketId::of(&meta)).collect()
    })
    .await
    .expect("display socket scan panicked")
}

/// Sees the display sockets that the compositors and X servers of this user's sessions create.
///
/// The daemon's environment usually lacks `WAYLAND_DISPLAY` and `DISPLAY`, so the watch looks for
/// every display socket that may belong to a session of this user. That includes the sockets of X
/// servers that run as root, such as a display manager's.
#[derive(Debug)]
pub struct DisplaySockets {
    dirs: Arc<DisplayDirs>,
    uid: u32,
    poll: Duration,
    /// Snapshot of display sockets present at the last baseline mark or poll.
    seen: HashSet<SocketId>,
    policy: HintPolicy,
}

impl DisplaySockets {
    pub fn of_this_user() -> Self {
        Self::in_dirs(DisplayDirs::of_this_process(), atuin_common::os::unix::uid(), POLL)
    }

    fn in_dirs(dirs: DisplayDirs, uid: u32, poll: Duration) -> Self {
        Self {
            dirs: Arc::new(dirs),
            uid,
            poll,
            seen: HashSet::new(),
            policy: HintPolicy::default(),
        }
    }

    /// Snapshots the currently present display sockets so only newly created sockets count.
    async fn mark(&mut self) {
        self.seen = snapshot_sockets(&self.dirs, self.uid).await;
    }

    /// Returns whether a display socket absent from [`Self::seen`] is now present.
    #[cfg(test)]
    async fn has_new_socket(&self) -> bool {
        let current = snapshot_sockets(&self.dirs, self.uid).await;
        current.iter().any(|id| !self.seen.contains(id))
    }
}

impl SessionWatch for DisplaySockets {
    fn can_spawn_without_start(&self) -> bool {
        true
    }

    fn on_no_desktop(&mut self) -> BoxFuture<'_, DesktopWait> {
        Box::pin(async move {
            let step = self.policy.on_no_desktop();
            if step.mark == MarkAction::Mark {
                self.mark().await;
            }
            step.wait
        })
    }

    fn on_session_reported(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if self.policy.on_autostart_report() == MarkAction::Mark {
                self.mark().await;
            }
        })
    }

    fn on_session_connected(&mut self) {
        self.policy.reset();
    }

    fn reset_patience(&mut self) {
        self.policy.reset();
    }

    fn wait_for_session(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            loop {
                let current = snapshot_sockets(&self.dirs, self.uid).await;
                let appeared = current.iter().any(|id| !self.seen.contains(id));
                self.seen = current;
                if appeared {
                    self.policy.on_display_hint();
                    info!("a display socket appeared, so desktop capture starts a helper");
                    return;
                }
                tokio::time::sleep(self.poll).await;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;
    use std::time::Duration;

    use rstest::{fixture, rstest};
    use tempfile::TempDir;

    use super::*;

    /// A watch of an empty runtime directory, and the directory until it drops.
    struct Watched {
        runtime: TempDir,
        watch: DisplaySockets,
    }

    #[fixture]
    fn watched() -> Watched {
        let runtime = tempfile::tempdir().expect("tempdir");
        let dirs = DisplayDirs {
            runtime: runtime.path().to_path_buf(),
            x11: runtime.path().join("x11"),
        };
        Watched {
            watch: DisplaySockets::in_dirs(
                dirs,
                atuin_common::os::unix::uid(),
                Duration::from_millis(20),
            ),
            runtime,
        }
    }

    impl Watched {
        fn socket(&self, name: &str) {
            UnixListener::bind(self.runtime.path().join(name)).expect("bind a socket");
        }
    }

    #[rstest]
    #[tokio::test]
    async fn a_socket_from_after_the_mark_counts_immediately(mut watched: Watched) {
        watched.watch.mark().await;
        watched.socket("wayland-1");

        assert!(watched.watch.has_new_socket().await);
    }

    #[rstest]
    #[tokio::test]
    async fn a_socket_from_before_the_mark_does_not_count(mut watched: Watched) {
        watched.socket("wayland-0");
        watched.watch.mark().await;

        assert!(!watched.watch.has_new_socket().await);
    }

    #[rstest]
    #[tokio::test]
    async fn wait_for_session_resolves_after_a_socket_appears(watched: Watched) {
        let Watched { runtime, mut watch } = watched;
        watch.mark().await;

        let waiting = watch.wait_for_session();
        tokio::pin!(waiting);
        // Poll the watcher before creating the socket so the test covers the async polling loop.
        assert!(
            tokio::time::timeout(Duration::from_millis(60), &mut waiting).await.is_err(),
            "wait_for_session should stay pending before any new socket exists"
        );

        UnixListener::bind(runtime.path().join("wayland-2")).expect("bind a socket");

        tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .expect("the watch saw the socket");
    }

    #[rstest]
    #[tokio::test]
    async fn wait_for_session_prunes_removed_sockets_and_detects_rebind(watched: Watched) {
        let Watched { runtime, mut watch } = watched;
        let path = runtime.path().join("wayland-0");
        let first = UnixListener::bind(&path).expect("bind first socket");
        watch.mark().await;
        assert!(!watch.seen.is_empty());

        {
            let waiting = watch.wait_for_session();
            tokio::pin!(waiting);
            assert!(
                tokio::time::timeout(Duration::from_millis(60), &mut waiting).await.is_err(),
                "existing socket should not trigger wait_for_session"
            );

            drop(first);
            std::fs::remove_file(&path).expect("unlink first socket");
            assert!(
                tokio::time::timeout(Duration::from_millis(60), &mut waiting).await.is_err(),
                "removing a socket should prune seen without triggering wait_for_session"
            );

            let _second = UnixListener::bind(&path).expect("rebind socket at the same path");
            tokio::time::timeout(Duration::from_secs(5), waiting)
                .await
                .expect("rebound socket should resolve wait_for_session");
        }
        assert_eq!(watch.seen.len(), 1);
    }

    #[rstest]
    #[tokio::test]
    async fn consecutive_wait_for_session_rounds_track_each_new_socket(watched: Watched) {
        let Watched { runtime, mut watch } = watched;
        watch.mark().await;

        let first_path = runtime.path().join("wayland-1");
        let first = UnixListener::bind(&first_path).expect("bind first socket");
        tokio::time::timeout(Duration::from_secs(5), watch.wait_for_session())
            .await
            .expect("first round saw wayland-1");
        assert_eq!(watch.seen.len(), 1);

        // Second round must stay pending until a different socket appears, and pruning must drop
        // wayland-1 once it is unlinked.
        {
            let waiting = watch.wait_for_session();
            tokio::pin!(waiting);
            assert!(
                tokio::time::timeout(Duration::from_millis(60), &mut waiting).await.is_err(),
                "second round should not re-trigger on already-seen wayland-1"
            );

            drop(first);
            std::fs::remove_file(&first_path).expect("unlink wayland-1");
            assert!(
                tokio::time::timeout(Duration::from_millis(60), &mut waiting).await.is_err(),
                "unlinking wayland-1 alone should not resolve the second round"
            );

            let _second = UnixListener::bind(runtime.path().join("wayland-2")).expect("bind");
            tokio::time::timeout(Duration::from_secs(5), waiting)
                .await
                .expect("second round saw wayland-2");
        }
        assert_eq!(watch.seen.len(), 1);
    }
}
