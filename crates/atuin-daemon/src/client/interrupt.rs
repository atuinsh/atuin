//! Client for the daemon's `ai.interrupt.Interrupt` gRPC service.

use atuin_client::settings::Settings;
use tonic::transport::Channel;

use super::{DaemonChannel, FromSettingsError};
use crate::grpc::ai::interrupt::pb;
use crate::grpc::ai::interrupt::pb::interrupt_client::InterruptClient as InterruptServiceClient;
use crate::grpc::request::ClientInterceptor;
use crate::service::ActiveService;
use crate::service::address::{ConnectError, DaemonAddress};

/// Client for the daemon's `ai.interrupt.Interrupt` service.
#[derive(Clone)]
pub struct InterruptClient {
    client: InterruptServiceClient<DaemonChannel>,
}

impl From<Channel> for InterruptClient {
    fn from(channel: Channel) -> Self {
        Self {
            client: InterruptServiceClient::with_interceptor(channel, ClientInterceptor),
        }
    }
}

impl InterruptClient {
    pub async fn new(address: impl Into<DaemonAddress>) -> Result<Self, ConnectError> {
        Ok(Self::from(address.into().channel().await?))
    }

    pub async fn from_settings(settings: &Settings) -> Result<Self, FromSettingsError> {
        Ok(Self::new(ActiveService::locate(&settings.daemon)?).await?)
    }

    pub async fn ingest_event(
        &mut self,
        request: pb::IngestEventRequest,
    ) -> Result<pb::IngestEventReply, tonic::Status> {
        Ok(self.client.ingest_event(request).await?.into_inner())
    }

    pub async fn drain(
        &mut self,
        session_id: impl Into<String>,
        include_toasts: bool,
    ) -> Result<Vec<pb::PendingDelivery>, tonic::Status> {
        let resp = self
            .client
            .drain(pb::DrainRequest {
                session_id: session_id.into(),
                include_toasts,
            })
            .await?
            .into_inner();
        Ok(resp.deliveries)
    }

    pub async fn prepare(
        &mut self,
        request: pb::PrepareRequest,
    ) -> Result<pb::PrepareReply, tonic::Status> {
        Ok(self.client.prepare(request).await?.into_inner())
    }

    pub async fn record_verdict(
        &mut self,
        request: pb::VerdictRequest,
    ) -> Result<pb::VerdictReply, tonic::Status> {
        Ok(self.client.record_verdict(request).await?.into_inner())
    }

    pub async fn control(
        &mut self,
        action: pb::ControlAction,
        session_id: Option<String>,
    ) -> Result<pb::ControlReply, tonic::Status> {
        Ok(self
            .client
            .control(pb::ControlRequest {
                action: action as i32,
                session_id,
            })
            .await?
            .into_inner())
    }
}
