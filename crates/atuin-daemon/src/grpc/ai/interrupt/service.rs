use std::sync::Arc;

use tonic::{Request, Response, Status};

use super::pb;
use super::pb::interrupt_server::Interrupt;
use crate::interrupt::evaluator::TriggerKind;
use crate::interrupt::state::{
    DeliveryKind, HarnessName, PendingDelivery, SessionMeta, SessionMetrics,
};
use crate::interrupt::{ControlAction, EventKind, InterruptEngine, SessionEvent};

#[derive(Clone)]
pub struct Service {
    engine: Arc<InterruptEngine>,
}

impl Service {
    #[must_use]
    pub const fn new(engine: Arc<InterruptEngine>) -> Self {
        Self { engine }
    }
}

#[tonic::async_trait]
impl Interrupt for Service {
    async fn ingest_event(
        &self,
        request: Request<pb::IngestEventRequest>,
    ) -> Result<Response<pb::IngestEventReply>, Status> {
        let req = request.into_inner();
        let session_id = req.session_id.trim().to_owned();
        if session_id.is_empty() {
            return Err(Status::invalid_argument("session_id is required"));
        }
        let kind = match pb::EventKind::try_from(req.kind) {
            Ok(pb::EventKind::SessionStart) => EventKind::SessionStart,
            Ok(pb::EventKind::Prompt) => EventKind::Prompt,
            Ok(pb::EventKind::ToolEdit) => EventKind::ToolEdit,
            Ok(pb::EventKind::ToolError) => EventKind::ToolError,
            Ok(pb::EventKind::TurnComplete) => EventKind::TurnComplete,
            _ => return Err(Status::invalid_argument("unsupported event kind")),
        };

        let ack = self.engine.handle_event(SessionEvent {
            session_id,
            harness: HarnessName::parse(&req.harness),
            kind,
            cwd: req.cwd,
            text: req.text,
            file_path: req.file_path,
            tool: req.tool,
            target: req.target,
            error: req.error,
            is_aborted: req.is_aborted,
            external_judge: req.external_judge,
            meta: SessionMeta {
                conversation_id: req.conversation_id,
                project_id: req.project_id,
            },
        });

        Ok(Response::new(pb::IngestEventReply {
            queued_evaluation: ack.queued_evaluation,
            pending_count: u32::try_from(ack.pending_count).unwrap_or(u32::MAX),
            enabled: ack.enabled,
        }))
    }

    async fn drain(
        &self,
        request: Request<pb::DrainRequest>,
    ) -> Result<Response<pb::DrainReply>, Status> {
        let req = request.into_inner();
        let session_id = req.session_id.trim();
        if session_id.is_empty() {
            return Err(Status::invalid_argument("session_id is required"));
        }
        let deliveries =
            self.engine.drain(session_id, req.include_toasts).into_iter().map(Into::into).collect();
        Ok(Response::new(pb::DrainReply { deliveries }))
    }

    async fn prepare(
        &self,
        request: Request<pb::PrepareRequest>,
    ) -> Result<Response<pb::PrepareReply>, Status> {
        let req = request.into_inner();
        let session_id = req.session_id.trim();
        if session_id.is_empty() {
            return Err(Status::invalid_argument("session_id is required"));
        }
        let trigger = match pb::TriggerKind::try_from(req.trigger) {
            Ok(pb::TriggerKind::TurnComplete) => TriggerKind::TurnComplete,
            Ok(pb::TriggerKind::ToolError) => TriggerKind::ToolError,
            Ok(pb::TriggerKind::Timer) => TriggerKind::Timer,
            _ => return Err(Status::invalid_argument("unsupported trigger kind")),
        };

        let out = self
            .engine
            .prepare(session_id, HarnessName::parse(&req.harness), trigger, req.cwd.as_deref())
            .await;

        Ok(Response::new(pb::PrepareReply {
            should_judge: out.should_judge,
            evaluation_id: out.evaluation_id,
            reason: out.reason,
            judge_prompt: out.judge_prompt,
            used_octavo_tools: out.used_octavo_tools,
            candidate_threads: u32::try_from(out.bundle.threads.len()).unwrap_or(u32::MAX),
            candidate_history: u32::try_from(out.bundle.history.len()).unwrap_or(u32::MAX),
        }))
    }

    async fn record_verdict(
        &self,
        request: Request<pb::VerdictRequest>,
    ) -> Result<Response<pb::VerdictReply>, Status> {
        let req = request.into_inner();
        let session_id = req.session_id.trim();
        if session_id.is_empty() {
            return Err(Status::invalid_argument("session_id is required"));
        }
        let out = self.engine.record_verdict(session_id, &req.evaluation_id, &req.raw_output);

        Ok(Response::new(pb::VerdictReply {
            delivery: out.delivery.map(Into::into),
            debug_log: out.debug_log,
        }))
    }

    async fn control(
        &self,
        request: Request<pb::ControlRequest>,
    ) -> Result<Response<pb::ControlReply>, Status> {
        let req = request.into_inner();
        let action = match pb::ControlAction::try_from(req.action) {
            Ok(pb::ControlAction::Status) => ControlAction::Status,
            Ok(pb::ControlAction::On) => ControlAction::On,
            Ok(pb::ControlAction::Off) => ControlAction::Off,
            _ => return Err(Status::invalid_argument("unsupported control action")),
        };

        let out = self
            .engine
            .control(action, req.session_id.as_deref().map(str::trim).filter(|s| !s.is_empty()))
            .await;

        if !out.found {
            return Err(Status::not_found(out.text));
        }

        Ok(Response::new(pb::ControlReply {
            enabled: out.enabled,
            text: out.text,
            metrics: out.metrics.map(Into::into),
            active_sessions: u32::try_from(out.active_sessions).unwrap_or(u32::MAX),
            atuin_mode: out.atuin_mode,
            org_slugs: out.org_slugs,
            judge_backend: out.judge_backend,
        }))
    }
}

impl From<PendingDelivery> for pb::PendingDelivery {
    fn from(value: PendingDelivery) -> Self {
        Self {
            id: value.id,
            kind: match value.kind {
                DeliveryKind::Toast => pb::DeliveryKind::Toast as i32,
                DeliveryKind::Interrupt => pb::DeliveryKind::Interrupt as i32,
            },
            text: value.text,
            markdown: value.markdown,
            thread_id: value.thread_id,
            created_at_ms: value.created_at_ms,
        }
    }
}

impl From<SessionMetrics> for pb::SessionMetrics {
    fn from(value: SessionMetrics) -> Self {
        Self {
            evaluations_run: value.evaluations_run,
            retrieve_latency_ms: value.retrieve_latency_ms,
            judge_calls: value.judge_calls,
            judge_skipped: value.judge_skipped,
            judge_latency_ms: value.judge_latency_ms,
            judge_input_tokens: value.judge_input_tokens,
            judge_cache_read_tokens: value.judge_cache_read_tokens,
            judge_output_tokens: value.judge_output_tokens,
            judge_cost_usd: value.judge_cost_usd,
            toasts_delivered: value.toasts_delivered,
            interrupts_delivered: value.interrupts_delivered,
            delivered_thread_ids: value.delivered_thread_ids,
        }
    }
}
