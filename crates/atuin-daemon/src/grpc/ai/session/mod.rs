pub mod pb;

use std::pin::Pin;
use std::sync::Arc;

use atuin_client::ai_session::{
    Appended, AtuinSessionId, HarnessSession, SearchTerms, SessionFilter, ThreadDeletion,
};
use atuin_common::harnesstools::session::SessionId;
use atuin_common::harnesstools::session::pushed::PushedMessage;
use futures::StreamExt;
use tokio_stream::Stream;
use tokio_stream::wrappers::errors::BroadcastStreamRecvError;
use tonic::metadata::MetadataValue;
use tonic::{Code, Request, Response, Status, Streaming};

use crate::DaemonHandle;
use crate::grpc::ai::agent::pb as agent;
use crate::grpc::ai::agent::pb::ParseError;
use crate::grpc::ai::session::pb::ai_session_server::AiSession as GrpcService;
use crate::grpc::ai::session::pb::{
    DeleteSessionsReply, DeleteSessionsRequest, GetSessionEvent, GetSessionRequest,
    HarnessFilterRequest, ImportSessionsEvent, ImportSessionsProgress, ImportSessionsRequest,
    ImportSessionsSummary, ListSessionsRequest, ProjectSyncedReply, ProjectSyncedRequest,
    PushMessagesReply, PushMessagesRequest, RebuildSessionsReply, RebuildSessionsRequest,
    SearchSessionsMatch, SearchSessionsRequest, SessionRefRequest, TailSessionsEvent,
    TailSessionsRequest, get_session_event, import_sessions_event, tail_sessions_event,
};
use crate::grpc::common::pb as common;
use crate::grpc::common::pb::Lagged;
use crate::session_capture::{
    AiHarnessSessionCapture, AppendError, ImportProgress, Origin, RebuildError, SessionTailEvent,
};

#[derive(Clone)]
pub struct Service {
    capture: crate::Startup<Arc<AiHarnessSessionCapture>>,
    /// Asked to sync once a background import is done.
    daemon: Option<DaemonHandle>,
}

impl Service {
    #[must_use]
    pub fn new(capture: Arc<AiHarnessSessionCapture>) -> Self {
        Self::starting(Some(capture).into())
    }

    pub(crate) fn starting(capture: crate::Startup<Arc<AiHarnessSessionCapture>>) -> Self {
        Self {
            capture,
            daemon: None,
        }
    }

    #[must_use]
    pub fn with_daemon(mut self, daemon: DaemonHandle) -> Self {
        self.daemon = Some(daemon);
        self
    }

    pub(crate) fn is_starting(&self) -> bool {
        self.capture.get().is_none()
    }

    /// Reads must never see a partial index. The client retries while it opens or recovers.
    fn recovered(&self) -> Result<Arc<AiHarnessSessionCapture>, Status> {
        let capture = self.capture.get().ok_or_else(starting_status)?;
        if capture.is_recovering() {
            return Err(rebuilding_status(capture.recovery_progress()));
        }
        Ok(capture)
    }

    /// A live turn can exist before any of its messages have been captured.
    pub(crate) async fn captured_id(&self, handle: &HarnessSession) -> Option<AtuinSessionId> {
        let capture = self.recovered().ok()?;
        Some(capture.get_session(handle).await.ok()??.atuin_id)
    }

    async fn opened(&self) -> Result<Arc<AiHarnessSessionCapture>, Status> {
        self.capture.wait().await.ok_or_else(|| Status::unavailable("Thread capture stopped"))
    }
}

/// Metadata key marking the `Unavailable` status returned while startup recovery rebuilds AI
/// sessions, carrying how far the rebuild has got as `<replayed>/<to replay>` records. A dropped
/// connection is `Unavailable` too; the marker is what tells a client this one is worth waiting
/// out.
const REBUILDING_METADATA: &str = "atuin-ai-sessions-rebuilding";

/// Unlike record replay, reindexing allows reads. Report it even on an empty result stream.
pub(crate) const REINDEXING_METADATA: &str = "atuin-threads-reindexing";

fn with_progress<T>(stream: T, progress: Option<u8>) -> Response<T> {
    let mut response = Response::new(stream);
    if let Some(percent) = progress {
        response
            .metadata_mut()
            .insert(REINDEXING_METADATA, MetadataValue::from(u16::from(percent)));
    }
    response
}

fn starting_status() -> Status {
    let mut status =
        Status::unavailable("Atuin is migrating the threads database. Try again shortly.");
    status.metadata_mut().insert(REBUILDING_METADATA, MetadataValue::from_static("0/0"));
    status
}

fn rebuilding_status((replayed, pending): (u64, u64)) -> Status {
    let mut status = Status::unavailable(format!(
        "Threads are being rebuilt from the record store ({replayed} of {pending} records); try \
         again shortly"
    ));
    let progress = MetadataValue::try_from(format!("{replayed}/{pending}"))
        .expect("digits and a slash are valid metadata");
    status.metadata_mut().insert(REBUILDING_METADATA, progress);
    status
}

/// How far the daemon has got rebuilding AI sessions after starting, when `status` says it still
/// is: records replayed, and roughly how many there are to replay. `None` for any other status.
#[must_use]
pub fn rebuild_progress(status: &Status) -> Option<(u64, u64)> {
    if status.code() != Code::Unavailable {
        return None;
    }
    let value = status.metadata().get(REBUILDING_METADATA)?.to_str().ok()?;
    let (replayed, pending) = value.split_once('/')?;
    Some((replayed.parse().ok()?, pending.parse().ok()?))
}

/// Whether `status` says the daemon is still rebuilding AI sessions after starting.
#[must_use]
pub fn is_rebuilding(status: &Status) -> bool {
    rebuild_progress(status).is_some()
}

#[tonic::async_trait]
impl GrpcService for Service {
    type ListSessionsStream = Pin<Box<dyn Stream<Item = Result<agent::Session, Status>> + Send>>;
    type GetSessionStream = Pin<Box<dyn Stream<Item = Result<GetSessionEvent, Status>> + Send>>;
    type SearchSessionsStream =
        Pin<Box<dyn Stream<Item = Result<SearchSessionsMatch, Status>> + Send>>;
    type TailSessionsStream = Pin<Box<dyn Stream<Item = Result<TailSessionsEvent, Status>> + Send>>;
    type ImportSessionsStream =
        Pin<Box<dyn Stream<Item = Result<ImportSessionsEvent, Status>> + Send>>;

    async fn list_sessions(
        &self,
        request: Request<ListSessionsRequest>,
    ) -> Result<Response<Self::ListSessionsStream>, Status> {
        let capture = self.recovered()?;
        let request = request.into_inner();
        let sessions = match (request.selector, request.filter) {
            (Some(_), Some(_)) => {
                return Err(Status::invalid_argument("use either selector or filter"));
            }
            (Some(selector), None) => capture.session_candidates(&selector).await,
            (None, filter) => {
                capture.list_sessions(&SessionFilter::try_from(filter.unwrap_or_default())?).await
            }
        }
        .map_err(|e| Status::internal(e.to_string()))?;

        // Stream one session per message so a long list never exceeds the gRPC message size limit.
        let stream = futures::stream::iter(
            sessions.into_iter().map(|session| Ok::<_, Status>(agent::Session::from(session))),
        );

        Ok(with_progress(Box::pin(stream), capture.reindex_progress()))
    }

    async fn get_session(
        &self,
        request: Request<GetSessionRequest>,
    ) -> Result<Response<Self::GetSessionStream>, Status> {
        let capture = self.recovered()?;
        let handle = request.into_inner().session()?;

        let session = capture
            .get_session(&handle)
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .ok_or_else(|| Status::not_found("session not found"))?;

        let leading = GetSessionEvent {
            event: Some(get_session_event::Event::Session(session.into())),
        };

        let messages = capture.messages(&handle).map(|message| {
            message
                .map(|message| GetSessionEvent {
                    event: Some(get_session_event::Event::Message(message.into())),
                })
                .map_err(|e| Status::internal(e.to_string()))
        });

        let stream = futures::stream::once(async move { Ok(leading) }).chain(messages);

        Ok(Response::new(Box::pin(stream)))
    }

    async fn delete_sessions(
        &self,
        request: Request<DeleteSessionsRequest>,
    ) -> Result<Response<DeleteSessionsReply>, Status> {
        let capture = self.recovered()?;
        if !capture.is_available() {
            return Err(Status::failed_precondition("Thread capture is unavailable"));
        }
        let request = request.into_inner();
        let sessions = request
            .sessions
            .into_iter()
            .map(HarnessSession::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        let (resolved_message_id, deletion) = if let Some(id) = request.message_id {
            let [session] = sessions.as_slice() else {
                return Err(Status::invalid_argument("a message needs exactly one thread"));
            };
            let suffix = if let Ok(uuid) = uuid::Uuid::try_parse(&id) {
                uuid.simple().to_string()
            } else if (8..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit()) {
                id
            } else {
                return Err(Status::invalid_argument("use a message id from `atuin threads show`"));
            };
            let matches = capture
                .message_deletions(session, &suffix)
                .await
                .map_err(|e| Status::internal(e.to_string()))?;
            match matches.as_slice() {
                [] => return Err(Status::not_found("no such message in this thread")),
                [(id, deletion)] => (Some(id.clone()), deletion.clone()),
                _ => {
                    return Err(Status::invalid_argument(
                        "ambiguous message id. Use the full id from `atuin threads show --style \
                         json`",
                    ));
                }
            }
        } else {
            (None, ThreadDeletion::Threads(sessions))
        };
        if !deletion.is_valid() {
            return Err(Status::invalid_argument("unknown or empty deletion target"));
        }
        if !request.dry_run {
            capture.delete(deletion).await.map_err(|e| match e {
                AppendError::Unavailable => Status::failed_precondition(e.to_string()),
                e => Status::internal(e.to_string()),
            })?;
            if let Some(daemon) = &self.daemon {
                daemon.request_sync();
            }
        }
        Ok(Response::new(DeleteSessionsReply {
            resolved_message_id,
        }))
    }

    async fn search_sessions(
        &self,
        request: Request<SearchSessionsRequest>,
    ) -> Result<Response<Self::SearchSessionsStream>, Status> {
        let capture = self.recovered()?;
        let SearchSessionsRequest {
            terms,
            limit,
            any_term,
            filter,
        } = request.into_inner();
        let filter = SessionFilter::try_from(filter.unwrap_or_default())?;

        let terms = if any_term {
            SearchTerms::Any(terms)
        } else {
            SearchTerms::All(terms)
        };

        let progress = capture.reindex_progress();
        let stream = capture.search(terms, &filter, limit, progress.is_some()).map(|result| {
            result.map(SearchSessionsMatch::from).map_err(|e| Status::internal(e.to_string()))
        });

        Ok(with_progress(Box::pin(stream), progress))
    }

    async fn tail_sessions(
        &self,
        request: Request<TailSessionsRequest>,
    ) -> Result<Response<Self::TailSessionsStream>, Status> {
        let harness = HarnessFilterRequest::harness(&request.into_inner())?;

        let stream = self
            .opened()
            .await?
            .subscribe()
            .filter(move |event| {
                let keep = match (harness, event) {
                    (_, Err(BroadcastStreamRecvError::Lagged(_))) => true,
                    (None, Ok(_)) => true,
                    (Some(harness), Ok(SessionTailEvent::SessionStarted(s))) => {
                        s.handle.harness == harness
                    }
                    (Some(harness), Ok(SessionTailEvent::SessionUpdated(s))) => {
                        s.handle.harness == harness
                    }
                    (Some(harness), Ok(SessionTailEvent::Message(m))) => {
                        m.session.harness == harness
                    }
                };
                std::future::ready(keep)
            })
            .map(|event| {
                Ok::<_, Status>(TailSessionsEvent {
                    event: Some(match event {
                        Ok(SessionTailEvent::SessionStarted(s)) => {
                            tail_sessions_event::Event::SessionStarted(s.into())
                        }
                        Ok(SessionTailEvent::SessionUpdated(s)) => {
                            tail_sessions_event::Event::SessionUpdated(s.into())
                        }
                        Ok(SessionTailEvent::Message(m)) => {
                            tail_sessions_event::Event::Message(m.into())
                        }
                        Err(BroadcastStreamRecvError::Lagged(n)) => {
                            tail_sessions_event::Event::Lagged(Lagged { dropped: n })
                        }
                    }),
                })
            });

        Ok(Response::new(Box::pin(stream)))
    }

    async fn rebuild_sessions(
        &self,
        _request: Request<RebuildSessionsRequest>,
    ) -> Result<Response<RebuildSessionsReply>, Status> {
        match self.opened().await?.rebuild().await {
            Ok(()) => Ok(Response::new(RebuildSessionsReply {})),
            Err(err @ RebuildError::Unavailable) => {
                Err(Status::failed_precondition(err.to_string()))
            }
            Err(err @ (RebuildError::Sidecar(_) | RebuildError::Aborted)) => {
                Err(Status::internal(err.to_string()))
            }
        }
    }

    async fn project_synced(
        &self,
        _request: Request<ProjectSyncedRequest>,
    ) -> Result<Response<ProjectSyncedReply>, Status> {
        self.opened().await?.project_synced().await;
        Ok(Response::new(ProjectSyncedReply {}))
    }

    async fn push_messages(
        &self,
        request: Request<Streaming<PushMessagesRequest>>,
    ) -> Result<Response<PushMessagesReply>, Status> {
        let sessions = self.opened().await?;
        sessions.recovery().finished().await;
        let mut batches = request.into_inner();
        let (mut push, mut read, mut pushed, mut duplicates) = (None, 0, 0, 0);
        let failed = |e: AppendError| match e {
            AppendError::Unavailable => Status::failed_precondition(e.to_string()),
            e => Status::internal(e.to_string()),
        };
        let mut count = |appended: Vec<Appended>| {
            let new = appended.iter().filter(|a| **a == Appended::New).count() as u64;
            (pushed, duplicates) = (pushed + new, duplicates + appended.len() as u64 - new);
        };
        // Each batch is captured as it comes, so the daemon never holds a whole push, and read as
        // the next lines of the one push.
        let streamed = async {
            while let Some(PushMessagesRequest {
                session,
                lines: batch,
                imported,
            }) = batches.message().await?
            {
                let session =
                    HarnessSession::try_from(session.ok_or(ParseError::Missing("session"))?)?;
                let (handle, capture) = match &mut push {
                    Some((handle, capture)) => (handle, capture),
                    None => {
                        let id = SessionId::from(String::from(session.session.clone()));
                        let origin = if imported {
                            Origin::Import
                        } else {
                            Origin::Live
                        };
                        let capture = sessions.push(session.harness, &id, origin);
                        let capture = capture.await.map_err(failed)?;
                        let (handle, capture) = push.insert((session.clone(), capture));
                        (handle, capture)
                    }
                };
                if *handle != session {
                    return Err(Status::invalid_argument(
                        "every batch of a push names one session",
                    ));
                }
                let mut lines = Vec::with_capacity(batch.len());
                for line in batch {
                    read += 1;
                    lines.push(
                        serde_json::from_str::<PushedMessage>(&line)
                            .map_err(|e| Status::invalid_argument(format!("line {read}: {e}")))?,
                    );
                }
                count(capture.lines(lines).await.map_err(failed)?);
            }
            Ok::<_, Status>(())
        }
        .await;
        // However the push ended (a bad line, the client gone), what its earlier batches left
        // waiting for a timed line is stored.
        let Some((_, capture)) = push else {
            streamed?;
            return Err(ParseError::Missing("session").into());
        };
        let finished = capture.finish().await.map_err(failed);
        streamed?;
        count(finished?);
        Ok(Response::new(PushMessagesReply { pushed, duplicates }))
    }

    async fn import_sessions(
        &self,
        request: Request<ImportSessionsRequest>,
    ) -> Result<Response<Self::ImportSessionsStream>, Status> {
        let capture = self.recovered()?;
        // A degraded store would otherwise stream an all-zero "success" summary; refuse instead so
        // the caller sees it is unavailable.
        if !capture.is_available() {
            return Err(Status::failed_precondition(
                "Thread capture is unavailable: the threads store failed to open or recover",
            ));
        }

        let request = request.into_inner();
        let harness = HarnessFilterRequest::harness(&request)?;

        if request.background {
            let import = capture.import(harness);
            let daemon = self.daemon.clone();
            tokio::spawn(async move {
                futures::pin_mut!(import);
                while let Some(progress) = import.next().await {
                    if let ImportProgress::Finished {
                        sessions,
                        imported,
                        failed,
                        ..
                    } = progress
                    {
                        tracing::info!(sessions, imported, failed, "imported threads");
                    }
                }
                if let Some(daemon) = daemon {
                    daemon.request_sync();
                }
            });
            return Ok(Response::new(Box::pin(futures::stream::empty())));
        }

        let stream = capture.import(harness).filter_map(|progress| {
            let event = match progress {
                ImportProgress::Session {
                    harness,
                    session,
                    imported,
                    skipped,
                    failed: _,
                } => import_sessions_event::Event::Progress(ImportSessionsProgress {
                    harness: harness as i32,
                    session_id: session.into(),
                    imported,
                    skipped,
                }),
                ImportProgress::Finished {
                    sessions,
                    imported,
                    skipped,
                    failed,
                } => import_sessions_event::Event::Summary(ImportSessionsSummary {
                    sessions,
                    imported,
                    skipped,
                    failed,
                }),
                // Folded into the summary's failed count by SessionImporter::run; never streamed.
                ImportProgress::ScanFailed { .. } => return std::future::ready(None),
            };
            std::future::ready(Some(Ok::<_, Status>(ImportSessionsEvent { event: Some(event) })))
        });

        Ok(Response::new(Box::pin(stream)))
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::session_capture::StoreState;

    #[rstest]
    #[tokio::test]
    async fn tail_sessions_returns_a_stream() {
        let cap = Arc::new(AiHarnessSessionCapture::nop().await);
        let svc = Service::new(cap);

        let result = svc.tail_sessions(Request::new(TailSessionsRequest { harness: None })).await;

        assert!(result.is_ok());
    }

    #[rstest]
    #[tokio::test]
    async fn search_sessions_rejects_an_unknown_harness() {
        let cap = Arc::new(AiHarnessSessionCapture::nop().await);
        let svc = Service::new(cap);

        let result = svc
            .search_sessions(Request::new(SearchSessionsRequest {
                terms: vec!["x".to_owned()],
                limit: 0,
                any_term: false,
                filter: Some(pb::SessionFilter {
                    harness: Some(9999),
                    ..pb::SessionFilter::default()
                }),
            }))
            .await;

        assert!(matches!(result, Err(ref e) if e.code() == tonic::Code::InvalidArgument));
    }

    #[rstest]
    #[tokio::test]
    async fn reads_are_refused_until_recovery_finishes() {
        let (cap, state) = AiHarnessSessionCapture::with_state(StoreState::Recovering).await;
        let svc = Service::new(Arc::new(cap));
        let list = || svc.list_sessions(Request::new(ListSessionsRequest::default()));
        let search = || {
            svc.search_sessions(Request::new(SearchSessionsRequest {
                terms: vec!["x".to_owned()],
                limit: 0,
                any_term: false,
                filter: None,
            }))
        };
        let import = || svc.import_sessions(Request::new(ImportSessionsRequest::default()));

        let rebuilding = |result: Result<(), Status>| result.is_err_and(|e| is_rebuilding(&e));
        assert!(rebuilding(list().await.map(drop)));
        assert!(rebuilding(search().await.map(drop)));
        assert!(rebuilding(import().await.map(drop)));

        state.send_replace(StoreState::Ready);
        assert!(list().await.is_ok());
        assert!(search().await.is_ok());
    }

    #[rstest]
    #[tokio::test]
    async fn a_failed_recovery_still_serves_reads() {
        let (cap, state) = AiHarnessSessionCapture::with_state(StoreState::Recovering).await;
        let svc = Service::new(Arc::new(cap));
        // Recovery ending without reporting (a panic) must not leave reads refused forever.
        drop(state);

        assert!(svc.list_sessions(Request::new(ListSessionsRequest::default())).await.is_ok());
    }

    #[rstest]
    #[tokio::test]
    async fn import_sessions_errors_when_capture_is_unavailable() {
        // The nop facade stands in for a failed session store: import must report unavailable
        // rather than stream an all-zero "success" summary.
        let cap = Arc::new(AiHarnessSessionCapture::nop().await);
        let svc = Service::new(cap);

        let result = svc.import_sessions(Request::new(ImportSessionsRequest::default())).await;

        assert!(matches!(result, Err(ref e) if e.code() == tonic::Code::FailedPrecondition));
    }

    #[rstest]
    fn the_rebuilding_status_carries_its_progress() {
        assert_eq!(rebuild_progress(&rebuilding_status((12, 340))), Some((12, 340)));
        assert_eq!(rebuild_progress(&Status::unavailable("transport error")), None);
    }
}
