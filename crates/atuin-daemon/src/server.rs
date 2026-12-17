use eyre::Result;

use crate::components::search::SearchGrpcService;
use crate::daemon::DaemonHandle;
use crate::grpc;
#[cfg(feature = "ai")]
use crate::grpc::ai::interrupt::pb::interrupt_server::InterruptServer;
#[cfg(feature = "ai")]
use crate::grpc::ai::session::pb::ai_session_server::AiSessionServer;
#[cfg(feature = "desktop-capture")]
use crate::grpc::desktop_capture::pb::desktop_capture_server::DesktopCaptureServer;
use crate::grpc::history::pb::history_server::HistoryServer;
#[cfg(feature = "octavo")]
use crate::grpc::octavo::pb::threads_server::ThreadsServer;
use crate::grpc::request::RequestSpanLayer;
use crate::grpc::userio::pb::user_io_server::UserIoServer;
use crate::grpc::versioning::StrictVersionLayer;
use crate::search::search_server::SearchServer;
use crate::service::address::DaemonListener;

/// The layer that ensures that all RPCs, except History/Shutdown (which we need in order to restart
/// the daemon), are the same between the client and the server version.
pub const STRICT_VERSION_LAYER: StrictVersionLayer =
    StrictVersionLayer::new(&["/history.History/Shutdown"]);

/// The gRPC services that the daemon serves.
pub struct Services {
    pub history: HistoryServer<grpc::HistoryService>,
    pub search: SearchServer<SearchGrpcService>,
    #[cfg(feature = "ai")]
    pub ai_session: AiSessionServer<grpc::AiSessionService>,
    #[cfg(feature = "ai")]
    pub interrupt: InterruptServer<grpc::InterruptService>,
    pub userio: UserIoServer<grpc::UserIoService>,
    #[cfg(feature = "desktop-capture")]
    pub desktop_capture: DesktopCaptureServer<grpc::DesktopCaptureService>,
    #[cfg(feature = "octavo")]
    pub octavo: ThreadsServer<grpc::OctavoService>,
}

/// Run the gRPC server with the given services.
///
/// This starts the gRPC server in the background and returns immediately.
/// The server will shut down when a ShutdownRequested event is received.
pub fn run_grpc_server(
    listener: DaemonListener,
    services: Services,
    handle: DaemonHandle,
) -> Result<()> {
    use tonic::transport::Server;

    let incoming = listener.into_incoming()?;

    // Create shutdown signal from daemon handle
    let shutdown_signal = async move {
        use crate::DaemonEvent;

        let mut rx = handle.subscribe();
        loop {
            match rx.recv().await {
                Ok(DaemonEvent::ShutdownRequested) => break,
                Ok(_) => {}
                Err(_) => break, // Channel closed
            }
        }
        eprintln!("Shutting down gRPC server...");
    };

    let router = Server::builder()
        .layer(STRICT_VERSION_LAYER)
        .layer(RequestSpanLayer)
        .add_service(services.history)
        .add_service(services.search);
    #[cfg(feature = "ai")]
    let router = router.add_service(services.ai_session).add_service(services.interrupt);
    let router = router.add_service(services.userio);
    #[cfg(feature = "desktop-capture")]
    let router = router.add_service(services.desktop_capture);
    #[cfg(feature = "octavo")]
    let router = router.add_service(services.octavo);

    // Spawn the server in the background
    tokio::spawn(async move {
        if let Err(e) = router.serve_with_incoming_shutdown(incoming, shutdown_signal).await {
            tracing::error!("gRPC server error: {e}");
        }
    });

    Ok(())
}
