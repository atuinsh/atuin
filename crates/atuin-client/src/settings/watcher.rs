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
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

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
/// Uses `notify` for cross-platform file watching and `tokio::sync::watch`
/// for efficient broadcast to multiple subscribers.
pub struct SettingsWatcher {
    /// Receiver for settings updates. Clone this to subscribe.
    rx: watch::Receiver<Arc<Settings>>,
    /// Keeps the file watcher alive for the lifetime of this struct; `None` when polling.
    _watcher: Option<RecommendedWatcher>,
}

impl SettingsWatcher {
    /// Create a new settings watcher.
    ///
    /// Loads initial settings and starts watching the config file for changes.
    /// Changes are debounced (500ms) to avoid multiple reloads during saves.
    pub fn new() -> Result<Self> {
        let initial_settings = Arc::new(Settings::new()?);
        let (tx, rx) = watch::channel(initial_settings);

        let config_path = Self::config_path();
        info!("starting config file watcher: {:?}", config_path);

        let watcher = Self::create_watcher(tx, &config_path);

        Ok(Self {
            rx,
            _watcher: watcher,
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

    /// Create the file watcher with debouncing, or poll the file if it cannot be watched.
    fn create_watcher(
        tx: watch::Sender<Arc<Settings>>,
        config_path: &Path,
    ) -> Option<RecommendedWatcher> {
        // Channel for debouncing file events
        let (debounce_tx, debounce_rx) = std::sync::mpsc::channel::<()>();

        // Spawn debounce thread
        let config_path_clone = config_path.to_path_buf();
        std::thread::spawn(move || {
            Self::debounce_loop(&debounce_rx, &tx, &config_path_clone);
        });

        match Self::watch_events(debounce_tx.clone(), config_path) {
            Ok(watcher) => Some(watcher),
            Err(e) => {
                warn!("cannot watch the config file, polling it instead: {e:#}");
                let config_path = config_path.to_path_buf();
                let last = Self::file_stamp(&config_path);
                std::thread::spawn(move || {
                    Self::poll_loop(&debounce_tx, &config_path, last, Duration::from_secs(1));
                });
                None
            }
        }
    }

    /// Signal `debounce_tx` on every filesystem event which may have changed the config file.
    fn watch_events(
        debounce_tx: std::sync::mpsc::Sender<()>,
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

    /// The modification time and size of the file, if it exists.
    fn file_stamp(path: &Path) -> Option<(Option<SystemTime>, u64)> {
        std::fs::metadata(path).ok().map(|meta| (meta.modified().ok(), meta.len()))
    }

    /// Signal `debounce_tx` each time the file's stamp differs from the last one seen.
    fn poll_loop(
        debounce_tx: &std::sync::mpsc::Sender<()>,
        config_path: &Path,
        mut last: Option<(Option<SystemTime>, u64)>,
        interval: Duration,
    ) {
        loop {
            std::thread::sleep(interval);
            let stamp = Self::file_stamp(config_path);
            if stamp != last {
                last = stamp;
                if debounce_tx.send(()).is_err() {
                    return;
                }
            }
        }
    }

    /// Debounce loop that batches file events and reloads settings.
    fn debounce_loop(
        rx: &std::sync::mpsc::Receiver<()>,
        tx: &watch::Sender<Arc<Settings>>,
        config_path: &Path,
    ) {
        const DEBOUNCE_DURATION: Duration = Duration::from_millis(500);

        loop {
            // Wait for first event
            if rx.recv().is_err() {
                // Channel closed, watcher was dropped
                debug!("config watcher debounce loop exiting");
                return;
            }

            // Drain any additional events within debounce window
            while rx.recv_timeout(DEBOUNCE_DURATION).is_ok() {
                // Keep draining
            }

            // Defensive: check if config file exists before reloading
            // (handles case where file was deleted - we'll get notified when it's recreated)
            if !config_path.exists() {
                debug!("config file does not exist, skipping reload: {:?}", config_path);
                continue;
            }

            // Now reload settings
            info!("config file changed, reloading settings: {:?}", config_path);
            match Settings::new() {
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
    use notify::event::{AccessKind, CreateKind, DataChange, MetadataKind, RemoveKind, RenameMode};
    use rstest::rstest;

    use super::*;

    #[rstest]
    fn polling_signals_a_changed_file() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        let (tx, rx) = std::sync::mpsc::channel();
        let poll_path = config.clone();
        std::thread::spawn(move || {
            SettingsWatcher::poll_loop(&tx, &poll_path, None, Duration::from_millis(10));
        });

        std::fs::write(&config, "a = 1").unwrap();
        rx.recv_timeout(Duration::from_secs(10)).expect("a new file should be signalled");

        std::fs::write(&config, "a = 12").unwrap();
        rx.recv_timeout(Duration::from_secs(10)).expect("a write should be signalled");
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
