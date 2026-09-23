//! [`UpdatesService`]: the `updates` pillar over IPC.

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::mpsc;
use uplink_core::tier::PermissionTier;
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::updates::{Command, ConfigureCommand, Event, ReadCommand, Response, Topic};

use super::hub::UpdatesHub;
use crate::authz::{AuthzDecision, ConsentGate, TierGate};
use crate::dispatch::{PillarService, RequestContext};

pub struct UpdatesService {
    hub: Arc<UpdatesHub>,
}

impl UpdatesService {
    pub fn new(hub: Arc<UpdatesHub>) -> Self {
        Self { hub }
    }

    fn refuse(decision: AuthzDecision) -> Result<(), RemoteError> {
        match decision {
            AuthzDecision::Allow => Ok(()),
            AuthzDecision::Deny { reason } => {
                Err(RemoteError::new(ErrorCode::PermissionDenied, reason))
            }
        }
    }
}

#[async_trait]
impl PillarService for UpdatesService {
    type Command = Command;
    type Topic = Topic;

    async fn handle(
        &self,
        command: Command,
        ctx: &RequestContext,
    ) -> Result<Response, RemoteError> {
        match command {
            Command::Read(ReadCommand::Status) => Ok(Response::Status(Box::new(self.hub.status()))),
            Command::Read(ReadCommand::Settings) => Ok(Response::Settings(self.hub.settings())),
            Command::Configure(command) => {
                Self::refuse(ConsentGate::check_command(&ctx.peer, &command))?;
                match command {
                    ConfigureCommand::CheckNow => {
                        Ok(Response::Status(Box::new(self.hub.check_now().await)))
                    }
                    ConfigureCommand::SetSettings(settings) => {
                        let stored = self.hub.set_settings(settings).await?;
                        tracing::info!(
                            peer = %ctx.peer,
                            check_enabled = stored.check_enabled,
                            auto_update = stored.auto_update,
                            "update settings changed over ipc"
                        );
                        Ok(Response::Settings(stored))
                    }
                    ConfigureCommand::Install { version } => {
                        // Configure-tier by design (item 12-7): the hub only
                        // installs the latest, strictly newer, verified
                        // release. Re-checked here from the peer's own token,
                        // independent of the dispatcher's authorizer.
                        Self::refuse(TierGate::check(&ctx.peer, PermissionTier::Configure))?;
                        tracing::info!(peer = %ctx.peer, %version, "update install requested over ipc");
                        Ok(Response::Status(Box::new(
                            self.hub.install(&version).await?,
                        )))
                    }
                }
            }
        }
    }

    async fn subscribe(
        &self,
        topic: Topic,
        _ctx: &RequestContext,
    ) -> Result<mpsc::Receiver<Event>, RemoteError> {
        let Topic::Status = topic;
        let mut status = self.hub.subscribe();
        let (tx, rx) = mpsc::channel(4);
        tokio::spawn(async move {
            loop {
                let current = status.borrow_and_update().clone();
                if tx.send(Event::Status(current)).await.is_err() {
                    break;
                }
                tokio::select! {
                    () = tx.closed() => break,
                    changed = status.changed() => if changed.is_err() { break },
                }
            }
        });
        Ok(rx)
    }
}
