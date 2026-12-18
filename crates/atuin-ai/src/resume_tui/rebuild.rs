//! Whether the daemon is still migrating the threads that the picker reads.
//!
//! On its first start after an upgrade, the daemon moves threads from the old encrypted store into
//! the threads tables in the background, so the picker's searches can come back partial, or empty.
//! The picker reads the threads tables directly and never waits for the daemon. It only asks the
//! daemon, now and then and briefly, whether the migration is running, and says so beside the
//! results. An unreachable daemon (not running, or not
//! answering in time) is never started, and says nothing.

use std::borrow::Borrow;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use atuin_client::settings::Settings;
use atuin_daemon::AiClient;
use tokio::sync::watch;

/// How long a probe may take, connecting included, before the daemon counts as unreachable.
const PROBE_TIMEOUT: Duration = Duration::from_millis(300);

/// The daemon is rebuilding the threads index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rebuilding {
    /// Records migrated from an earlier version, and roughly how many there are to migrate. A
    /// rebuild that isn't a migration reports `(0, 0)`.
    pub progress: (u64, u64),
}

impl Rebuilding {
    /// The picker's status line while it lasts.
    #[must_use]
    pub fn status(&self) -> String {
        let (migrated, pending) = self.progress;
        if pending > 0 {
            format!(
                "migrating data from an earlier version: {migrated} of {pending} records; results \
                 may be incomplete"
            )
        } else {
            "rebuilding the threads index; results may be incomplete".to_owned()
        }
    }
}

/// Asks whether the session index is being rebuilt. Tests swap it for one that asks nothing.
#[async_trait]
pub trait RebuildProbe: Send + Sync {
    /// `None` when it isn't, or when nobody can say (the daemon isn't reachable).
    async fn rebuilding(&self) -> Option<Rebuilding>;
}

/// Asks the daemon over its socket, without starting it, giving up after [`PROBE_TIMEOUT`].
///
/// `S` holds the settings: an `Arc<Settings>` for a probe that outlives its caller, or a
/// `&Settings` for one asked once.
pub struct DaemonProbe<S> {
    settings: S,
}

impl<S> DaemonProbe<S> {
    #[must_use]
    pub const fn new(settings: S) -> Self {
        Self { settings }
    }
}

#[async_trait]
impl<S: Borrow<Settings> + Send + Sync> RebuildProbe for DaemonProbe<S> {
    async fn rebuilding(&self) -> Option<Rebuilding> {
        let probe = async {
            let mut client = AiClient::from_settings(self.settings.borrow()).await.ok()?;
            client.rebuild_status().await.ok()?
        };
        let progress = tokio::time::timeout(PROBE_TIMEOUT, probe).await.ok().flatten()?;
        Some(Rebuilding { progress })
    }
}

/// Ask `probe` at once and then every `every`, until the receiver is dropped: the receiver
/// changes whenever the answer does.
pub fn watch(probe: Arc<dyn RebuildProbe>, every: Duration) -> watch::Receiver<Option<Rebuilding>> {
    let (tx, rx) = watch::channel(None);
    tokio::spawn(async move {
        loop {
            let now = probe.rebuilding().await;
            tx.send_if_modified(|was| {
                let changed = *was != now;
                *was = now;
                changed
            });
            tokio::select! {
                () = tokio::time::sleep(every) => {}
                () = tx.closed() => return,
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use atuin_common::path::AbsPathBuf;
    use parking_lot::Mutex;
    use rstest::rstest;

    use super::*;

    /// Answers from a script, then not rebuilding.
    struct Scripted(Mutex<Vec<Option<Rebuilding>>>);

    #[async_trait]
    impl RebuildProbe for Scripted {
        async fn rebuilding(&self) -> Option<Rebuilding> {
            let mut script = self.0.lock();
            if script.is_empty() {
                None
            } else {
                script.remove(0)
            }
        }
    }

    fn at(replayed: u64, pending: u64) -> Rebuilding {
        Rebuilding {
            progress: (replayed, pending),
        }
    }

    #[rstest]
    #[tokio::test]
    async fn the_watch_follows_the_rebuild_until_it_ends() {
        let script = vec![Some(at(1, 10)), Some(at(1, 10)), Some(at(5, 10)), None];
        let mut rx = watch(Arc::new(Scripted(Mutex::new(script))), Duration::from_millis(1));
        let mut seen = Vec::new();
        while seen.last() != Some(&None) {
            tokio::time::timeout(Duration::from_secs(10), rx.changed()).await.unwrap().unwrap();
            seen.push(*rx.borrow_and_update());
        }
        // Only the changes: the repeated answer isn't one.
        assert_eq!(seen, vec![Some(at(1, 10)), Some(at(5, 10)), None]);
    }

    #[rstest]
    #[case::progress(
        at(1200, 5000),
        "migrating data from an earlier version: 1200 of 5000 records; results may be incomplete"
    )]
    #[case::nothing_to_replay(at(0, 0), "rebuilding the threads index; results may be incomplete")]
    fn the_status_says_how_far_it_has_got(#[case] rebuilding: Rebuilding, #[case] want: &str) {
        assert_eq!(rebuilding.status(), want);
    }

    /// With no daemon listening, the probe says nothing, and quickly.
    #[cfg(unix)]
    #[rstest]
    #[tokio::test]
    async fn an_unreachable_daemon_says_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::utc();
        settings.daemon.socket_path = AbsPathBuf::new(dir.path().join("nobody.sock")).ok();
        settings.daemon.pidfile_path =
            AbsPathBuf::new(dir.path().join("atuin-daemon.pid")).unwrap();
        let started = std::time::Instant::now();
        assert_eq!(DaemonProbe::new(Arc::new(settings)).rebuilding().await, None);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(!dir.path().join("nobody.sock").exists(), "no daemon was started");
    }
}
