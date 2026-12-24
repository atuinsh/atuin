//! Core daemon infrastructure.
//!
//! This module provides the foundational types for building the atuin daemon:
//!
//! - [`DaemonState`]: Shared state owned by the daemon
//! - [`DaemonHandle`]: A lightweight, cloneable handle for accessing daemon state
//! - [`Component`]: A trait for implementing daemon components
//!   (dispatched over via the [`AnyComponent`] enum)
//! - [`Daemon`]: The main daemon orchestrator
//! - [`DaemonBuilder`]: Builder for constructing and configuring the daemon

use std::sync::Arc;

use atuin_client::api_client::caps_client;
use atuin_client::database::Sqlite as HistoryDatabase;
use atuin_client::record::sqlite_store::SqliteStore;
use atuin_client::settings::Settings;
use atuin_common::encryption::paseto_v4;
use atuin_domain::caps::CapClient;
use atuin_kv::database::Database as KvDatabase;
use atuin_scripts::database::Database as ScriptsDatabase;
use enum_dispatch::enum_dispatch;
use eyre::{Context, Result};
use tokio::sync::{Notify, RwLock, RwLockReadGuard, broadcast};

use crate::components::SearchComponent;
use crate::events::DaemonEvent;

// ============================================================================
// DaemonState
// ============================================================================

/// Shared state owned by the daemon.
///
/// This contains all the resources that components and services need access to.
/// The state is wrapped in an `Arc` and accessed via [`DaemonHandle`].
pub struct DaemonState {
    // Event bus
    event_tx: broadcast::Sender<DaemonEvent>,

    // Configuration (mutable - can be reloaded)
    settings: RwLock<Arc<Settings>>,

    // Encryption key (immutable - derived at startup)
    encryption_key: paseto_v4::Key,

    // Database handles
    history_db: HistoryDatabase,
    kv_db: KvDatabase,
    scripts_db: ScriptsDatabase,
    store: SqliteStore,

    // Reads the server's advertised capabilities (e.g. the packfile record count).
    caps: Arc<CapClient>,

    // Wakes the sync worker before its interval is up.
    sync_requested: Notify,
}

// ============================================================================
// DaemonHandle
// ============================================================================

/// A lightweight handle to the daemon's shared state.
///
/// This is the primary way for components, gRPC services, and spawned tasks to
/// interact with the daemon. It provides access to:
///
/// - Event emission and subscription
/// - Configuration (settings, encryption key)
/// - Database handles
///
/// The handle is cheaply cloneable (wraps an `Arc`) and can be freely passed
/// around to any code that needs daemon access.
///
/// # Example
///
/// ```ignore
/// // Request a graceful shutdown
/// handle.shutdown();
///
/// // Access settings
/// let settings = handle.settings().await;
/// let sync_freq = settings.daemon.sync_frequency;
///
/// // Access database
/// let history = handle.history_db().load(id).await?;
/// ```
#[derive(Clone)]
pub struct DaemonHandle {
    state: Arc<DaemonState>,
}

impl DaemonHandle {
    // ---- Events ----

    /// Emit an event to the daemon's event bus.
    ///
    /// This is fire-and-forget - if no receivers are listening (which shouldn't
    /// happen in normal operation), the event is dropped silently.
    pub fn emit(&self, event: DaemonEvent) {
        if let Err(e) = self.state.event_tx.send(event) {
            tracing::warn!("failed to emit event (no receivers?): {e}");
        }
    }

    /// Subscribe to the event bus.
    ///
    /// Returns a receiver that will receive all events emitted after this call.
    /// Useful for components that need to listen for events outside of the
    /// normal `handle_event` callback flow.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<DaemonEvent> {
        self.state.event_tx.subscribe()
    }

    /// Request graceful shutdown of the daemon.
    pub fn shutdown(&self) {
        self.emit(DaemonEvent::ShutdownRequested);
    }

    /// Have the sync worker sync now rather than at its next interval, as after an import.
    pub fn request_sync(&self) {
        self.state.sync_requested.notify_one();
    }

    /// Until [`Self::request_sync`] is called.
    pub async fn sync_requested(&self) {
        self.state.sync_requested.notified().await;
    }

    // ---- Configuration ----

    /// Get the current settings.
    ///
    /// This acquires a read lock on the settings. Clone the `Arc` if you
    /// need to hold onto them.
    pub async fn settings(&self) -> RwLockReadGuard<'_, Arc<Settings>> {
        self.state.settings.read().await
    }

    /// Apply already-loaded settings and emit a SettingsReloaded event.
    ///
    /// Components listening for `SettingsReloaded` can then re-read settings via
    /// `handle.settings()` to pick up the changes.
    pub async fn apply_settings(&self, settings: Arc<Settings>) {
        *self.state.settings.write().await = settings;
        self.emit(DaemonEvent::SettingsReloaded);
        tracing::info!("settings applied");
    }

    /// Get the encryption key.
    #[must_use]
    pub fn encryption_key(&self) -> &paseto_v4::Key {
        &self.state.encryption_key
    }

    // ---- Database ----

    /// Get a reference to the history database.
    #[must_use]
    pub fn history_db(&self) -> &HistoryDatabase {
        &self.state.history_db
    }

    /// Get a reference to the kv database.
    #[must_use]
    pub fn kv_db(&self) -> &KvDatabase {
        &self.state.kv_db
    }

    /// Get a reference to the scripts database.
    #[must_use]
    pub fn scripts_db(&self) -> &ScriptsDatabase {
        &self.state.scripts_db
    }

    /// Get a reference to the record store.
    #[must_use]
    pub fn store(&self) -> &SqliteStore {
        &self.state.store
    }

    // ---- Capabilities ----

    /// Get the capability reader for the configured sync server.
    #[must_use]
    pub fn caps(&self) -> &Arc<CapClient> {
        &self.state.caps
    }
}

impl std::fmt::Debug for DaemonHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonHandle").finish_non_exhaustive()
    }
}

// ============================================================================
// Component Trait
// ============================================================================

/// A daemon component that handles a specific domain.
///
/// Components are the building blocks of the daemon. Each component:
///
/// - Has a unique name for logging and debugging
/// - Can optionally expose gRPC services
/// - Receives a [`DaemonHandle`] on startup for accessing daemon resources
/// - Handles events from the event bus
/// - Performs cleanup on shutdown
///
/// # Lifecycle
///
/// 1. **Construction**: Component is created (usually via `new()`)
/// 2. **Start**: `start()` is called with a [`DaemonHandle`]
/// 3. **Running**: `handle_event()` is called for each event on the bus
/// 4. **Shutdown**: `stop()` is called for cleanup
///
/// # Example
///
/// ```ignore
/// pub struct MyComponent {
///     handle: Option<DaemonHandle>,
/// }
///
/// impl Component for MyComponent {
///     fn name(&self) -> &'static str { "my-component" }
///
///     async fn start(&mut self, handle: DaemonHandle) -> Result<()> {
///         self.handle = Some(handle);
///         Ok(())
///     }
///
///     async fn handle_event(&mut self, event: &DaemonEvent) -> Result<()> {
///         match event {
///             DaemonEvent::SomeEvent => {
///                 // Handle the event
///                 if let Some(handle) = &self.handle {
///                     handle.emit(DaemonEvent::ResponseEvent);
///                 }
///             }
///             _ => {}
///         }
///         Ok(())
///     }
///
///     async fn stop(&mut self) -> Result<()> {
///         Ok(())
///     }
/// }
/// ```
#[enum_dispatch]
#[allow(async_fn_in_trait, reason = "only used within our code and we don't need it to be Send")]
pub trait Component: Send + Sync + Into<AnyComponent> {
    /// Human-readable name for logging and debugging.
    fn name(&self) -> &'static str;

    /// Called once at startup.
    ///
    /// Store the handle if you need to emit events or access daemon resources
    /// later. The handle is cheaply cloneable, so feel free to clone it for
    /// spawned tasks.
    async fn start(&mut self, handle: DaemonHandle) -> Result<()>;

    /// Handle an incoming event.
    ///
    /// Called for every event on the bus. To emit new events in response,
    /// use the handle stored during `start()`. Events emitted here will be
    /// processed in subsequent event loop iterations.
    async fn handle_event(&mut self, event: &DaemonEvent) -> Result<()>;

    /// Called on graceful shutdown.
    ///
    /// Use this to clean up resources, abort spawned tasks, etc.
    async fn stop(&mut self) -> Result<()>;
}

/// Static-dispatch enum over the daemon components.
#[enum_dispatch(Component)]
pub enum AnyComponent {
    Search(SearchComponent),
}

// ============================================================================
// Daemon
// ============================================================================

/// The main daemon orchestrator.
///
/// The daemon manages components, runs the event loop, and coordinates startup
/// and shutdown. It is constructed via [`DaemonBuilder`].
///
/// # Event Loop
///
/// The daemon runs a simple event loop:
///
/// 1. Wait for an event on the bus
/// 2. Dispatch the event to all components (in registration order)
/// 3. Components may emit new events in response
/// 4. Repeat until `ShutdownRequested` is received
///
/// Events emitted during handling are queued and processed in subsequent
/// iterations, ensuring the loop eventually drains.
pub struct Daemon {
    components: Vec<AnyComponent>,
    handle: DaemonHandle,
    /// The event loop's receiver, which subscribes when the daemon is built. The event loop then
    /// sees what was emitted before it ran, such as a shutdown that a task requested.
    events: broadcast::Receiver<DaemonEvent>,
}

impl Daemon {
    /// Create a new daemon builder.
    #[must_use]
    pub fn builder(settings: Arc<Settings>) -> DaemonBuilder {
        DaemonBuilder::new(settings)
    }

    /// Get a clone of the daemon handle.
    ///
    /// The handle can be used to emit events, access settings, etc.
    #[must_use]
    pub fn handle(&self) -> DaemonHandle {
        self.handle.clone()
    }

    /// Start all components.
    ///
    /// This must be called before `run_event_loop()`. It initializes all
    /// registered components with the daemon handle.
    pub async fn start_components(&mut self) -> Result<()> {
        for component in &mut self.components {
            tracing::info!(component = component.name(), "starting component");
            component
                .start(self.handle.clone())
                .await
                .with_context(|| format!("failed to start component: {}", component.name()))?;
        }
        Ok(())
    }

    /// Run the daemon event loop.
    ///
    /// This processes events until a ShutdownRequested event is received.
    /// Components must be started first via `start_components()`.
    pub async fn run_event_loop(&mut self) -> Result<()> {
        loop {
            match self.events.recv().await {
                Ok(DaemonEvent::ShutdownRequested) => {
                    tracing::info!("shutdown requested, stopping daemon");
                    break;
                }
                Ok(event) => {
                    tracing::debug!(?event, "processing event");
                    self.dispatch_event(&event).await;
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(skipped = n, "event receiver lagged, some events were dropped");
                }
                Err(broadcast::error::RecvError::Closed) => {
                    tracing::info!("event bus closed, stopping daemon");
                    break;
                }
            }
        }
        Ok(())
    }

    /// Stop all components.
    ///
    /// This performs graceful shutdown of all components.
    pub async fn stop_components(&mut self) {
        for component in &mut self.components {
            tracing::info!(component = component.name(), "stopping component");
            if let Err(e) = component.stop().await {
                tracing::error!(
                    component = component.name(),
                    error = ?e,
                    "error stopping component"
                );
            }
        }
        tracing::info!("all components stopped");
    }

    /// Run the daemon.
    ///
    /// This is a convenience method that starts components, runs the event loop,
    /// and handles shutdown. It does not return until the daemon is shut down.
    pub async fn run(mut self) -> Result<()> {
        self.start_components().await?;
        self.run_event_loop().await?;
        self.stop_components().await;
        tracing::info!("daemon stopped");
        Ok(())
    }

    async fn dispatch_event(&mut self, event: &DaemonEvent) {
        for component in &mut self.components {
            if let Err(e) = component.handle_event(event).await {
                tracing::error!(
                    component = component.name(),
                    error = ?e,
                    "error handling event"
                );
            }
        }
    }
}

// ============================================================================
// DaemonBuilder
// ============================================================================

/// Builder for constructing a [`Daemon`].
///
/// # Example
///
/// ```ignore
/// let daemon = Daemon::builder(settings)
///     .store(store)
///     .history_db(history_db)
///     .kv_db(kv_db)
///     .scripts_db(scripts_db)
///     .component(SearchComponent::new(settings.clone()).await)
///     .build()
///     .await?;
///
/// daemon.run().await?;
/// ```
pub struct DaemonBuilder {
    settings: Arc<Settings>,
    store: Option<SqliteStore>,
    history_db: Option<HistoryDatabase>,
    kv_db: Option<KvDatabase>,
    scripts_db: Option<ScriptsDatabase>,
    components: Vec<AnyComponent>,
}

impl DaemonBuilder {
    /// Create a new daemon builder with the given settings.
    #[must_use]
    pub fn new(settings: Arc<Settings>) -> Self {
        Self {
            settings,
            store: None,
            history_db: None,
            kv_db: None,
            scripts_db: None,
            components: Vec::new(),
        }
    }

    /// Set the record store.
    #[must_use]
    pub fn store(mut self, store: SqliteStore) -> Self {
        self.store = Some(store);
        self
    }

    /// Set the history database.
    #[must_use]
    pub fn history_db(mut self, db: HistoryDatabase) -> Self {
        self.history_db = Some(db);
        self
    }

    /// Set the kv database.
    #[must_use]
    pub fn kv_db(mut self, db: KvDatabase) -> Self {
        self.kv_db = Some(db);
        self
    }

    /// Set the scripts database.
    #[must_use]
    pub fn scripts_db(mut self, db: ScriptsDatabase) -> Self {
        self.scripts_db = Some(db);
        self
    }

    /// Register a component.
    ///
    /// Components are started in registration order and stopped in reverse order.
    #[must_use]
    pub fn component(mut self, component: impl Component) -> Self {
        self.components.push(component.into());
        self
    }

    /// Build the daemon.
    ///
    /// This loads the encryption key and creates the daemon state.
    pub fn build(self) -> Result<Daemon> {
        let store = self.store.ok_or_else(|| eyre::eyre!("store is required"))?;
        let history_db = self.history_db.ok_or_else(|| eyre::eyre!("history_db is required"))?;
        let kv_db = self.kv_db.ok_or_else(|| eyre::eyre!("kv_db is required"))?;
        let scripts_db = self.scripts_db.ok_or_else(|| eyre::eyre!("scripts_db is required"))?;

        // Load encryption key
        let encryption_key = paseto_v4::Key::try_load_or_generate(&self.settings.key_path)
            .context("could not load encryption key")?;

        // Create the event bus
        let (event_tx, events) = broadcast::channel(64);

        // One capability reader for the whole daemon: shared by the history component's packing
        // path and injected into every sync tick's client, so the server is only polled by one
        // warmer.
        let caps = caps_client(&self.settings).context("failed to build the capability reader")?;

        // Create the shared state
        let state = Arc::new(DaemonState {
            event_tx,
            settings: RwLock::new(self.settings),
            encryption_key,
            history_db,
            kv_db,
            scripts_db,
            store,
            caps,
            sync_requested: Notify::new(),
        });

        // Create the handle (just a reference to the state)
        let handle = DaemonHandle { state };

        Ok(Daemon {
            components: self.components,
            handle,
            events,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use atuin_client::settings::DbLocation;
    use atuin_common::path::AbsPathBuf;
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[tokio::test]
    async fn a_shutdown_before_the_event_loop_runs_stops_it() {
        let tmp = tempfile::tempdir().unwrap();
        let file = |name: &str| AbsPathBuf::new(tmp.path().join(name)).unwrap();
        let mut settings = Settings::utc();
        settings.db_path = DbLocation::File(file("history.db"));
        settings.record_store_path = DbLocation::File(file("records.db"));
        settings.key_path = file("key");
        settings.kv.db_path = DbLocation::File(file("kv.db"));
        settings.scripts.db_path = DbLocation::File(file("scripts.db"));
        let timeout = Duration::from_secs(5);
        let store = SqliteStore::new(&settings.record_store_path, timeout).await.unwrap();
        let history_db = HistoryDatabase::new(&settings.db_path, timeout).await.unwrap();
        let kv_db = KvDatabase::new(&settings.kv.db_path, timeout).await.unwrap();
        let scripts_db = ScriptsDatabase::new(&settings.scripts.db_path, timeout).await.unwrap();
        let mut daemon = Daemon::builder(Arc::new(settings))
            .store(store)
            .history_db(history_db)
            .kv_db(kv_db)
            .scripts_db(scripts_db)
            .build()
            .unwrap();

        daemon.handle().shutdown();

        tokio::time::timeout(timeout, daemon.run_event_loop())
            .await
            .expect("the event loop sees the shutdown")
            .unwrap();
    }
}
