//! Config file watching for automatic settings reload.
//!
//! This module provides a `SettingsWatcher` that monitors the config file
//! for changes and broadcasts updated settings via a `tokio::sync::watch` channel.
//!
//! # Example
//!
//! ```no_run
//! use atuin_client::settings::watcher::global_settings_watcher;
//!
//! async fn example() -> eyre::Result<()> {
//!     let watcher = global_settings_watcher()?;
//!     let mut rx = watcher.subscribe();
//!
//!     // React to settings changes
//!     while rx.changed().await.is_ok() {
//!         let settings = rx.borrow();
//!         println!("Settings updated!");
//!     }
//!     Ok(())
//! }
//! ```

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use atuin_common::path::AbsPathBuf;
use eyre::{Result, WrapErr};
use notify::event::{EventKind, ModifyKind};
use notify::{Config as NotifyConfig, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::watch;
use tracing::{debug, error, info, warn};

use super::Settings;

/// Global singleton for the settings watcher.
static SETTINGS_WATCHER: OnceLock<Result<SettingsWatcher, String>> = OnceLock::new();

/// Get the global settings watcher singleton.
///
/// Initializes the watcher on first call. Subsequent calls return the same instance.
/// The watcher monitors the config file for changes and broadcasts updates.
pub fn global_settings_watcher() -> Result<&'static SettingsWatcher> {
    let result = SETTINGS_WATCHER.get_or_init(|| SettingsWatcher::new().map_err(|e| e.to_string()));

    match result {
        Ok(watcher) => Ok(watcher),
        Err(e) => Err(eyre::eyre!("{}", e)),
    }
}

/// Watches the config file for changes and broadcasts updated settings.
///
/// If filesystem notifications cannot start, the watcher polls the config file once a second.
pub struct SettingsWatcher {
    /// Receiver for settings updates. Clone this to subscribe.
    rx: watch::Receiver<Arc<Settings>>,
    /// Keeps the file watcher alive for the lifetime of this struct.
    _watcher: Option<RecommendedWatcher>,
    /// Dropping the last sender stops the debounce thread even when there is no native watcher.
    _events: mpsc::Sender<()>,
}

impl SettingsWatcher {
    /// Create a new settings watcher.
    ///
    /// Loads initial settings and starts watching the config file for changes.
    /// Changes are debounced (500ms) to avoid multiple reloads during saves.
    pub fn new() -> Result<Self> {
        Self::watch(Self::config_path(), Settings::new, Self::create_watcher)
    }

    fn watch(
        config_path: PathBuf,
        load: impl Fn() -> Result<Settings> + Send + 'static,
        start: impl FnOnce(mpsc::Sender<()>, &Path) -> Result<RecommendedWatcher>,
    ) -> Result<Self> {
        info!("starting config file watcher: {:?}", config_path);

        let (events, changes) = mpsc::channel();
        let watcher = start(events.clone(), &config_path)
            .inspect_err(|error| {
                warn!(
                    ?config_path,
                    error = %format_args!("{error:#}"),
                    "could not watch the config directory, polling the config file"
                );
            })
            .ok();
        // Start observing the file before loading it so an edit during the load is visible.
        let poll = watcher.is_none().then(|| ConfigPoll::new(&config_path));
        let (tx, rx) = watch::channel(Arc::new(load()?));
        std::thread::Builder::new().name("config watcher".into()).spawn(move || {
            Self::debounce_loop(&changes, &tx, &config_path, poll, load);
        })?;

        Ok(Self {
            rx,
            _watcher: watcher,
            _events: events,
        })
    }

    /// Subscribe to settings updates.
    ///
    /// Returns a receiver that will be notified when settings change.
    /// Use `changed().await` to wait for the next update, then `borrow()`
    /// to access the current settings.
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<Arc<Settings>> {
        self.rx.clone()
    }

    /// Get the current settings without subscribing to updates.
    #[must_use]
    pub fn current(&self) -> Arc<Settings> {
        self.rx.borrow().clone()
    }

    /// Get the config file path.
    fn config_path() -> PathBuf {
        atuin_common::dirs::config_path("config.toml")
    }

    /// Send changes to the config file to the debounce thread.
    fn create_watcher(
        debounce_tx: mpsc::Sender<()>,
        config_path: &Path,
    ) -> Result<RecommendedWatcher> {
        // Clone config_path for use in the watcher callback
        let config_path_for_watcher = config_path.to_path_buf();

        // Canonicalize config path for reliable comparison on macOS
        // (handles symlinks like /var -> /private/var)
        let canonical_config_path = AbsPathBuf::canonicalize(&config_path_for_watcher)
            .map_or_else(|_| config_path_for_watcher.clone(), PathBuf::from);

        // Create file watcher
        let mut watcher = RecommendedWatcher::new(
            move |res: Result<notify::Event, notify::Error>| {
                match res {
                    Ok(event) => {
                        // Defensive: if paths is empty, we can't filter, so assume
                        // it might be our config file and trigger a reload to be safe
                        if event.paths.is_empty() {
                            warn!(
                                "config watcher: event has no paths, triggering reload to be safe"
                            );
                            let _ = debounce_tx.send(());
                            return;
                        }

                        // Only react to events for our specific config file
                        // (filter out editor temp files, backups, etc.)
                        let is_config_file = event.paths.iter().any(|path| {
                            // Canonicalize for reliable comparison (handles macOS symlinks)
                            let canonical_event_path = AbsPathBuf::canonicalize(path)
                                .map_or_else(|_| path.clone(), PathBuf::from);

                            // Check if this event is for our config file
                            // (either exact match or the file was renamed to our config)
                            canonical_event_path == canonical_config_path
                                || path.file_name() == config_path_for_watcher.file_name()
                        });

                        if !is_config_file {
                            return;
                        }

                        if reloads_on(event.kind) {
                            debug!("config file event detected: {:?}", event);
                            // Send to debounce channel (ignore send errors - receiver might be gone)
                            let _ = debounce_tx.send(());
                        }
                    }
                    Err(e) => {
                        error!("file watcher error: {}", e);
                    }
                }
            },
            NotifyConfig::default(),
        )
        .wrap_err("failed to create file watcher")?;

        // Watch the config file's parent directory (some editors create new files)
        let watch_path = config_path.parent().unwrap_or(config_path);

        // Defensive: ensure watch path exists before trying to watch
        if !watch_path.exists() {
            warn!("config directory does not exist, creating it: {:?}", watch_path);
            std::fs::create_dir_all(watch_path)
                .wrap_err_with(|| format!("failed to create config directory: {watch_path:?}"))?;
        }

        watcher
            .watch(watch_path, RecursiveMode::NonRecursive)
            .wrap_err_with(|| format!("failed to watch config directory: {watch_path:?}"))?;

        info!("config file watcher initialized for: {:?}", watch_path);
        Ok(watcher)
    }

    /// Debounce loop that batches file events and reloads settings.
    fn debounce_loop(
        rx: &mpsc::Receiver<()>,
        tx: &watch::Sender<Arc<Settings>>,
        config_path: &Path,
        mut poll: Option<ConfigPoll>,
        load: impl Fn() -> Result<Settings>,
    ) {
        const DEBOUNCE_DURATION: Duration = Duration::from_millis(500);
        const POLL_INTERVAL: Duration = Duration::from_secs(1);

        let mut pending = false;
        loop {
            // Check again at the end of the debounce window. A further edit restarts the wait.
            let event = if pending {
                rx.recv_timeout(DEBOUNCE_DURATION)
            } else if poll.is_some() {
                rx.recv_timeout(POLL_INTERVAL)
            } else {
                rx.recv().map_err(RecvTimeoutError::from)
            };
            let changed = match event {
                Ok(()) => true,
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {
                    poll.as_mut().is_some_and(|poll| poll.changed(config_path))
                }
            };
            if changed {
                pending = true;
                continue;
            }
            if !pending {
                continue;
            }
            pending = false;

            // Defensive: check if config file exists before reloading
            // (handles case where file was deleted - we'll get notified when it's recreated)
            if !config_path.exists() {
                debug!("config file does not exist, skipping reload: {:?}", config_path);
                continue;
            }

            // Now reload settings
            info!("config file changed, reloading settings: {:?}", config_path);
            match load() {
                Ok(settings) => {
                    if tx.send(Arc::new(settings)).is_err() {
                        // All receivers dropped
                        debug!("all settings subscribers dropped, exiting");
                        return;
                    }
                    info!("settings reloaded successfully");
                }
                Err(e) => {
                    warn!("failed to reload settings: {}", e);
                    // Keep the old settings, don't broadcast the error
                }
            }
        }
    }
}

/// Compare the file contents so an atomic save with the same size and timestamp is visible.
struct ConfigPoll {
    previous: Option<Vec<u8>>,
}

impl ConfigPoll {
    fn new(path: &Path) -> Self {
        Self {
            previous: std::fs::read(path).ok(),
        }
    }

    fn changed(&mut self, path: &Path) -> bool {
        let current = std::fs::read(path).ok();
        if current == self.previous {
            return false;
        }
        self.previous = current;
        true
    }
}

/// Whether an event on the config file may have changed its contents: a write, a create, or a
/// rename onto it, which is how editors that save atomically (and `sed -i`) replace the file. A
/// rename away from it is let through too; the reload skips a file that no longer exists.
fn reloads_on(kind: EventKind) -> bool {
    matches!(
        kind,
        EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Name(_) | ModifyKind::Any)
            | EventKind::Create(_)
    )
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use atuin_common::env::MockEnv;
    use notify::event::{AccessKind, CreateKind, DataChange, MetadataKind, RemoveKind, RenameMode};
    use rstest::rstest;
    use tokio::time::timeout;

    use super::*;

    #[rstest]
    #[tokio::test]
    async fn a_failed_watcher_polls_until_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_owned();
        let path = home.join("config.toml");
        std::fs::write(&path, "inline_height = 10").unwrap();
        let load = move || {
            // The initial load and the reload run on different threads.
            let env = MockEnv::install();
            env.set("ATUIN_HOME", &home);
            env.set("HOME", &home);
            Settings::new()
        };
        let watcher = SettingsWatcher::watch(path.clone(), load, |_, _| {
            Err(notify::Error::io(std::io::Error::other("injected")).into())
        })
        .unwrap();
        let mut settings = watcher.subscribe();
        assert_eq!(settings.borrow().inline_height, 10);

        // The editor replaces the file without changing its size or modification time.
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let replacement = dir.path().join("new.toml");
        std::fs::write(&replacement, "inline_height = 20").unwrap();
        File::options().write(true).open(&replacement).unwrap().set_modified(modified).unwrap();
        std::fs::rename(replacement, &path).unwrap();
        timeout(Duration::from_secs(5), settings.changed()).await.unwrap().unwrap();
        assert_eq!(settings.borrow().inline_height, 20);

        drop(watcher);
        assert!(timeout(Duration::from_secs(5), settings.changed()).await.unwrap().is_err());
    }

    #[rstest]
    fn polling_detects_a_recreated_config_and_skips_unchanged_contents() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "auto_sync = false").unwrap();
        let mut poll = ConfigPoll::new(&path);
        assert!(!poll.changed(&path));
        std::fs::remove_file(&path).unwrap();
        assert!(poll.changed(&path));
        assert!(!poll.changed(&path));
        std::fs::write(&path, "auto_sync = false").unwrap();
        assert!(poll.changed(&path));
        assert!(!poll.changed(&path));
    }

    #[rstest]
    fn reloads_on_writes_creates_and_renames_onto_the_file() {
        assert!(reloads_on(EventKind::Modify(ModifyKind::Data(DataChange::Content))));
        assert!(reloads_on(EventKind::Create(CreateKind::File)));
        assert!(reloads_on(EventKind::Modify(ModifyKind::Name(RenameMode::To))));
        assert!(reloads_on(EventKind::Modify(ModifyKind::Name(RenameMode::Both))));

        assert!(!reloads_on(EventKind::Access(AccessKind::Read)));
        assert!(!reloads_on(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Permissions))));
        assert!(!reloads_on(EventKind::Remove(RemoveKind::File)));
    }
}
