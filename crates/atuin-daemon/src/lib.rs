#[cfg(feature = "ai")]
use std::num::NonZeroUsize;
use std::sync::Arc;

#[cfg(feature = "ai")]
use atuin_client::ai_session::{AiSessionDatabase, AiSessionStore};
use atuin_client::database::Sqlite as HistoryDatabase;
use atuin_client::history::store::HistoryStore;
use atuin_client::record::sqlite_store::SqliteStore;
use atuin_client::settings::Settings;
use atuin_client::settings::watcher::global_settings_watcher;
#[cfg(feature = "ai")]
use atuin_common::sync::BlockingPool;
use atuin_common::userio::log::SINK;
use atuin_kv::database::Database as KvDatabase;
use atuin_scripts::database::Database as ScriptsDatabase;
use eyre::{Context, Result};

use crate::desktop_capture::DesktopCapture;
#[cfg(feature = "ai")]
use crate::grpc::ai::interrupt::pb::interrupt_server::InterruptServer;
#[cfg(feature = "ai")]
use crate::grpc::ai::session::pb::ai_session_server::AiSessionServer;
#[cfg(feature = "desktop-capture")]
use crate::grpc::desktop_capture::pb::desktop_capture_server::DesktopCaptureServer;
use crate::grpc::history::pb::history_server::HistoryServer;
use crate::grpc::userio::pb::user_io_server::UserIoServer;
use crate::service::address::DaemonListener;
#[cfg(feature = "ai")]
use crate::session_capture::AiHarnessSessionCapture;

pub mod client;
pub mod components;
pub mod daemon;
#[cfg_attr(not(feature = "desktop-capture"), path = "desktop_capture/unavailable.rs")]
mod desktop_capture;
mod disk_budget;
pub mod events;
mod flusher;
pub mod grpc;
pub(crate) mod history_journal;
#[cfg(feature = "ai")]
pub mod interrupt;
#[cfg(feature = "octavo")]
mod octavo;
mod output_capture;
pub mod search;
pub mod server;
pub mod service;
#[cfg(feature = "ai")]
pub mod session_capture;
mod sync;

// Re-export core daemon types for convenience
// Re-export client helpers
#[cfg(feature = "ai")]
pub use client::{AiClient, InterruptClient, ThreadsClient};
pub use client::{DaemonStatusError, HistoryClient};
#[cfg(feature = "desktop-capture")]
pub use client::{
    DeleteFilter, DesktopCaptureClient, RecentActivityQuery, SearchQuery, SegmentsFilter,
    SnapshotChoice, SnapshotsBudget, TallyFilter,
};
// Re-export components
pub use components::SearchComponent;
pub use daemon::{AnyComponent, Daemon, DaemonBuilder, DaemonHandle};
#[cfg(feature = "desktop-capture")]
pub use desktop_capture::{
    HELPER_NAME, Requested, StopFile, StopFileError, helper_path,
    signing::{Signing, SigningError, SigningFiles},
    store_exists,
};
pub use events::DaemonEvent;
pub use history_journal::{
    CmdCancelError, CmdDeleteError, CmdEvent, CmdFinishError, CmdRebuildError, FinishedCmd,
    GetCmdInFlightError, HistoryJournal, RegisterOutputError,
};
pub use output_capture::{
    CaptureError, DeleteOutputError, GetOutputError, OutputCaptureEngine, OutputLine, OutputMatch,
};

/// A resource published once during startup. Consumers can use what is ready
/// immediately or wait when the operation requires it.
#[cfg(feature = "ai")]
#[derive(Clone, Debug)]
struct Startup<T>(tokio::sync::watch::Receiver<Option<T>>);

#[cfg(feature = "ai")]
impl<T: Clone> Startup<T> {
    fn channel() -> (tokio::sync::watch::Sender<Option<T>>, Self) {
        let (tx, rx) = tokio::sync::watch::channel(None);
        (tx, Self(rx))
    }

    fn get(&self) -> Option<T> {
        self.0.borrow().clone()
    }

    async fn wait(&self) -> Option<T> {
        self.0.clone().wait_for(Option::is_some).await.ok()?.clone()
    }
}

#[cfg(feature = "ai")]
impl<T> From<Option<T>> for Startup<T> {
    fn from(value: Option<T>) -> Self {
        Self(tokio::sync::watch::channel(value).1)
    }
}

/// Blocking work running at once in the daemon's [`BlockingPool`]. Tokio's own blocking pool
/// allows 512 threads, past macOS's default soft limit of 256 open files.
#[cfg(feature = "ai")]
const MAX_BLOCKING_WORKERS: NonZeroUsize = NonZeroUsize::new(32).expect("32 is non-zero");

/// The daemon's version (the Atuin version).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Boot the daemon using the new component-based architecture.
///
/// This creates a daemon with the search component, spawns the background sync
/// engine, starts the gRPC server with their services on `listener`, and runs the event loop.
pub async fn boot(
    settings: Arc<Settings>,
    listener: DaemonListener,
    store: SqliteStore,
    history_db: HistoryDatabase,
) -> Result<()> {
    // The daemon has no terminal: what it would tell the user goes to the clients listening to it.
    let userio = grpc::UserIoService::default();
    let _userio = SINK.push(userio.clone());

    // Create the components
    let search_component = SearchComponent::new(Arc::clone(&settings)).await;
    #[cfg(feature = "ai")]
    let blocking_pool = BlockingPool::new(MAX_BLOCKING_WORKERS);

    let output_capture = match settings.output.limits() {
        Some(limits) => {
            OutputCaptureEngine::open(settings.command_capture_dir(), limits.max_disk_usage).await
        }
        None => OutputCaptureEngine::nop(),
    };

    // Get the gRPC services before moving components into the daemon
    // (The services share state with the components via Arc)
    let search_service = search_component.grpc_service(output_capture.store());
    let search_index = search_component.index().clone();

    let kv_db = KvDatabase::new(&settings.kv.db_path, settings.local_timeout)
        .await
        .context("failed to open the kv database")?;
    let scripts_db = ScriptsDatabase::new(&settings.scripts.db_path, settings.local_timeout)
        .await
        .context("failed to open the scripts database")?;

    // Build the daemon
    let mut daemon = Daemon::builder(settings.clone())
        .store(store)
        .history_db(history_db)
        .kv_db(kv_db)
        .scripts_db(scripts_db)
        .component(search_component)
        .build()?;

    let handle = daemon.handle();

    let host_id = settings.host_id().await?;

    #[cfg(feature = "ai")]
    let (db_tx, ai_session_db) = Startup::channel();
    #[cfg(feature = "ai")]
    let records = AiSessionStore::builder()
        .store(handle.store().clone())
        .host_id(host_id)
        .key(handle.encryption_key().clone())
        .build();
    // Before capture, which tells it of each row it captures.
    #[cfg(feature = "octavo")]
    let octavo = Arc::new(
        octavo::Octavo::open(&settings, handle.clone(), records.clone(), ai_session_db.clone())
            .await,
    );
    #[cfg(feature = "ai")]
    let capture_setting = session_capture::CaptureSetting::from(settings.threads.enabled);
    #[cfg(feature = "ai")]
    let (capture_tx, capture) = Startup::channel();
    #[cfg(feature = "ai")]
    let sessions = grpc::AiSessionService::starting(capture).with_daemon(handle.clone());
    // Sync can queue downloads while the sidecar opens. Its projector drains them
    // after recovery has caught up with the record store.
    #[cfg(feature = "ai")]
    let (projector, downloads) = tokio::sync::mpsc::unbounded_channel();
    #[cfg(feature = "ai")]
    let _opening = tokio_util::task::AbortOnDropHandle::new(tokio::spawn({
        let settings = settings.clone();
        let capture_setting = capture_setting.clone();
        #[cfg(feature = "octavo")]
        let octavo = octavo.clone();
        async move {
            let db = open_threads(&settings).await;
            db_tx.send_replace(db.clone());
            drop(db_tx);
            let capture = match db {
                Some(db) => {
                    let capture = AiHarnessSessionCapture::open_with(
                        records.clone(),
                        db.clone(),
                        capture_setting,
                        session_capture::ToolCapture::from_setting(settings.threads.capture_tools),
                        session_capture::CapturePolicy::from_settings(&settings),
                        blocking_pool,
                        #[cfg(feature = "octavo")]
                        octavo,
                        #[cfg(test)]
                        None,
                    );
                    capture.recovery().spawn_projector_for(records, db, downloads);
                    capture
                }
                None => AiHarnessSessionCapture::nop().await,
            };
            capture_tx.send_replace(Some(Arc::new(capture)));
        }
    }));

    #[cfg(feature = "ai")]
    let interrupt_engine = {
        let retriever = Arc::new(interrupt::retrieve::DaemonRetriever::starting(
            ai_session_db,
            handle.history_db().clone(),
            handle.clone(),
        ));
        let engine = interrupt::InterruptEngine::new(&settings, retriever);
        engine.spawn_sweep();
        engine
    };

    #[cfg(feature = "ai")]
    let ai_session_projector = Some(projector);
    #[cfg(not(feature = "ai"))]
    let ai_session_projector = None;
    let _sync_engine =
        sync::SyncEngine::spawn(handle.clone(), search_index.clone(), ai_session_projector);

    let history_store =
        HistoryStore::new(handle.store().clone(), host_id, handle.encryption_key().clone());
    let journal = Arc::new(HistoryJournal::new(
        handle.caps().clone(),
        history_store,
        handle.history_db().clone(),
        search_index,
        output_capture,
    ));
    let history = grpc::HistoryService::new(journal, handle.clone());
    #[cfg(feature = "ai")]
    let history = history.with_threads(sessions.clone());
    let history_service = HistoryServer::new(history);
    // A push's message can be one large line (a tool's whole result), clipped only in capture.
    #[cfg(feature = "ai")]
    let ai_session_service = AiSessionServer::new(sessions).max_decoding_message_size(usize::MAX);
    #[cfg(feature = "ai")]
    let interrupt_service =
        InterruptServer::new(grpc::InterruptService::new(interrupt_engine.clone()));

    // Start all components first (so gRPC services can work)
    daemon.start_components().await?;

    // Open desktop capture only after every fallible boot step has succeeded so the supervisor
    // is never leaked by an early boot failure.
    let desktop_capture = Arc::new(DesktopCapture::open(&settings).await);

    // Spawn config file watcher to reload settings on changes
    if let Ok(watcher) = global_settings_watcher() {
        let mut settings_rx = watcher.subscribe();
        let watcher_handle = handle.clone();
        let desktop_capture = Arc::clone(&desktop_capture);
        #[cfg(feature = "ai")]
        let interrupt_watcher = interrupt_engine.clone();
        tokio::spawn(async move {
            tracing::info!("config file watcher started");
            while settings_rx.changed().await.is_ok() {
                // Use the already-loaded settings from the watcher
                // (avoids parsing the config file twice)
                let new_settings = (*settings_rx.borrow()).clone();
                #[cfg(feature = "ai")]
                capture_setting.set(new_settings.threads.enabled);
                desktop_capture.apply_settings(&new_settings);
                #[cfg(feature = "ai")]
                interrupt_watcher.apply_settings(&new_settings);
                watcher_handle.apply_settings(new_settings).await;
            }
            tracing::debug!("config file watcher stopped");
        });
    } else {
        tracing::warn!(
            "failed to start config file watcher; settings changes will require daemon restart"
        );
    }

    // Spawn signal handler to emit ShutdownRequested on Ctrl+C/SIGTERM
    let signal_handle = handle.clone();
    tokio::spawn(async move {
        shutdown_signal().await;
        tracing::info!("received shutdown signal");
        signal_handle.shutdown();
    });

    // Start the gRPC server in the background
    let services = server::Services {
        history: history_service,
        search: search_service.build(handle.clone()),
        #[cfg(feature = "ai")]
        ai_session: ai_session_service,
        #[cfg(feature = "ai")]
        interrupt: interrupt_service,
        userio: UserIoServer::new(userio),
        #[cfg(feature = "desktop-capture")]
        desktop_capture: DesktopCaptureServer::new(grpc::DesktopCaptureService::new(Arc::clone(
            &desktop_capture,
        ))),
        #[cfg(feature = "octavo")]
        octavo: grpc::octavo::pb::threads_server::ThreadsServer::new(grpc::OctavoService::new(
            octavo,
        )),
    };
    let run_result = match server::run_grpc_server(listener, services, handle) {
        Ok(()) => daemon.run_event_loop().await,
        Err(err) => Err(err),
    };

    // Stop all components on shutdown, even when starting the server or running the loop failed.
    #[cfg(feature = "ai")]
    interrupt_engine.stop();
    daemon.stop_components().await;
    desktop_capture.shutdown().await;

    run_result?;
    tracing::info!("daemon shut down complete");
    Ok(())
}

#[cfg(feature = "ai")]
async fn open_threads(settings: &Settings) -> Option<AiSessionDatabase> {
    // A rename that failed midway can leave the WAL apart from its database, so open neither.
    let migrated = atuin_client::ai_session::migrate_sidecar_name(settings);
    let ai_session_db_path = atuin_client::ai_session::sidecar_path(settings);
    match migrated {
        Err(err) => {
            tracing::error!(
                ?err,
                "failed to rename ai_session_sidecar.db to threads.db; capture is disabled"
            );
            None
        }
        Ok(()) => match AiSessionDatabase::open(&ai_session_db_path).await {
            Ok(db) => Some(db),
            Err(err) => {
                tracing::error!(
                    ?err,
                    path = ?ai_session_db_path,
                    "failed to open the ai-session sidecar; ai-session capture is disabled"
                );
                None
            }
        },
    }
}

/// Wait for a shutdown signal (Ctrl+C or SIGTERM).
#[cfg(unix)]
async fn shutdown_signal() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("failed to register sigterm handler");
    let mut int = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
        .expect("failed to register sigint handler");

    tokio::select! {
        _ = term.recv() => {},
        _ = int.recv() => {},
    }
}

/// Wait for a shutdown signal (Ctrl+C).
#[cfg(not(unix))]
async fn shutdown_signal() {
    tokio::signal::ctrl_c().await.expect("failed to listen for ctrl+c");
}
