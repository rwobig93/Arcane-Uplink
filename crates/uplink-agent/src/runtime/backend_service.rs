//! [`BackendService`]: the `PillarBackend -> PillarService` adapter, plus
//! [`UnavailableBackend`] for pillars whose `build` failed. The adapter puts
//! every `Configure` command through [`ConsentGate`] before the backend.

use std::marker::PhantomData;

use async_trait::async_trait;
use tokio::sync::mpsc;
use uplink_collectors::service::{BackendContext, BuildError, PillarBackend, SharedBackend};
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::pillar::{PillarCommand, PillarTopic};

use crate::authz::{AuthzDecision, CommandConsent, ConsentGate};
use crate::dispatch::{PillarService, RequestContext};

pub struct BackendService<C: PillarCommand, T: PillarTopic> {
    backend: SharedBackend<C, T>,
}

impl<C: PillarCommand, T: PillarTopic> BackendService<C, T> {
    pub fn new(backend: SharedBackend<C, T>) -> Self {
        Self { backend }
    }

    fn context(ctx: &RequestContext) -> BackendContext {
        BackendContext {
            peer: Some(ctx.peer.clone()),
            protocol_version: ctx.protocol_version,
        }
    }
}

#[async_trait]
impl<C: PillarCommand + CommandConsent, T: PillarTopic> PillarService for BackendService<C, T> {
    type Command = C;
    type Topic = T;

    async fn handle(&self, command: C, ctx: &RequestContext) -> Result<C::Response, RemoteError> {
        if let Some(class) = command.configure_class() {
            if let AuthzDecision::Deny { reason } = ConsentGate::check(&ctx.peer, class) {
                return Err(RemoteError::new(ErrorCode::PermissionDenied, reason));
            }
        }
        self.backend.handle(command, &Self::context(ctx)).await
    }

    async fn subscribe(
        &self,
        topic: T,
        ctx: &RequestContext,
    ) -> Result<mpsc::Receiver<T::Event>, RemoteError> {
        self.backend.subscribe(topic, &Self::context(ctx)).await
    }
}

/// Keeps a pillar registered when its `build` failed, answering every call
/// with the build error instead of `UnknownPillar`.
pub struct UnavailableBackend<C, T> {
    reason: String,
    _types: PhantomData<fn() -> (C, T)>,
}

impl<C: PillarCommand, T: PillarTopic> UnavailableBackend<C, T> {
    pub fn new(err: &BuildError) -> Self {
        Self {
            reason: format!("pillar '{}' is unavailable: {err}", C::PILLAR),
            _types: PhantomData,
        }
    }

    fn error(&self) -> RemoteError {
        RemoteError::new(ErrorCode::Internal, self.reason.clone())
    }
}

#[async_trait]
impl<C: PillarCommand, T: PillarTopic> PillarBackend for UnavailableBackend<C, T> {
    type Command = C;
    type Topic = T;

    async fn handle(&self, _command: C, _ctx: &BackendContext) -> Result<C::Response, RemoteError> {
        Err(self.error())
    }

    async fn subscribe(
        &self,
        _topic: T,
        _ctx: &BackendContext,
    ) -> Result<mpsc::Receiver<T::Event>, RemoteError> {
        Err(self.error())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use parking_lot::Mutex;
    use uplink_proto::agent;
    use uplink_proto::pillar::NoTopic;
    use uplink_proto::transport::{PeerCredentials, WindowsPeer};

    use super::*;

    #[derive(Default)]
    struct RecordingBackend {
        seen: Mutex<Option<BackendContext>>,
    }

    #[async_trait]
    impl PillarBackend for RecordingBackend {
        type Command = agent::Command;
        type Topic = NoTopic;

        async fn handle(
            &self,
            _command: agent::Command,
            ctx: &BackendContext,
        ) -> Result<agent::Response, RemoteError> {
            *self.seen.lock() = Some(ctx.clone());
            Ok(agent::Response::Ack)
        }

        async fn subscribe(
            &self,
            topic: NoTopic,
            _ctx: &BackendContext,
        ) -> Result<mpsc::Receiver<NoTopic>, RemoteError> {
            match topic {}
        }
    }

    fn request_context() -> RequestContext {
        RequestContext {
            peer: PeerCredentials::Windows(WindowsPeer {
                pid: 7,
                user_sid: "S-1-5-21-7".into(),
                is_local_system: false,
                is_elevated_admin: false,
                is_interactive: true,
            }),
            protocol_version: 3,
        }
    }

    #[tokio::test]
    async fn forwards_commands_with_the_caller_context() {
        let backend = Arc::new(RecordingBackend::default());
        let service = BackendService::new(backend.clone());
        let response = service
            .handle(
                agent::Command::Read(agent::ReadCommand::Status),
                &request_context(),
            )
            .await
            .unwrap();
        assert_eq!(response, agent::Response::Ack);
        let seen = backend.seen.lock().clone().expect("backend was called");
        assert_eq!(seen.protocol_version, 3);
        assert!(matches!(seen.peer, Some(PeerCredentials::Windows(peer)) if peer.pid == 7));
    }

    #[tokio::test]
    async fn configure_commands_pass_the_consent_gate_before_the_backend() {
        let backend = Arc::new(RecordingBackend::default());
        let service = BackendService::new(backend.clone());
        let err = service
            .handle(
                agent::Command::Configure(agent::ConfigureCommand::RotateLocalApiToken),
                &request_context(),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::PermissionDenied);
        assert!(
            backend.seen.lock().is_none(),
            "the backend must not be called"
        );

        // `LocalSetting` admits whoever the tier check did.
        let mut ctx = request_context();
        for interactive in [true, false] {
            if let PeerCredentials::Windows(peer) = &mut ctx.peer {
                peer.is_interactive = interactive;
            }
            let restart = agent::Command::Configure(agent::ConfigureCommand::Restart);
            assert!(service.handle(restart, &ctx).await.is_ok());
        }
    }

    #[tokio::test]
    async fn unavailable_backend_reports_the_build_error() {
        let backend = UnavailableBackend::<agent::Command, NoTopic>::new(&BuildError::Failed(
            "no sampler".into(),
        ));
        let err = backend
            .handle(
                agent::Command::Read(agent::ReadCommand::Status),
                &BackendContext::in_process(),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Internal);
        assert!(err.message.contains("'agent'") && err.message.contains("no sampler"));
    }
}
