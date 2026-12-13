//! Typed access to the `actions` pillar over the host bridge.

use std::sync::Arc;

use iced::futures::future::BoxFuture;
use uplink_host::ipc::HostHandle;
use uplink_proto::actions::{
    ActRequest, ActionCapabilities, Command, ConfigureCommand, JobId, JobView, ReadCommand,
    Response, WatchToken, PILLAR,
};

use crate::client::{Failure, PillarClient};

/// The calls entity actions make to the service. A trait so tests inject a fake.
pub trait ActionsApi: Send + Sync {
    fn capabilities(&self) -> BoxFuture<'_, Result<ActionCapabilities, Failure>>;
    fn act(&self, request: ActRequest) -> BoxFuture<'_, Result<JobView, Failure>>;
    fn job(&self, id: JobId) -> BoxFuture<'_, Result<JobView, Failure>>;
    fn watched_job(&self, token: WatchToken) -> BoxFuture<'_, Result<Option<JobView>, Failure>>;
    fn cancel_job(&self, id: JobId) -> BoxFuture<'_, Result<(), Failure>>;
    fn cancel_watched_job(&self, token: WatchToken) -> BoxFuture<'_, Result<(), Failure>>;
}

#[derive(Clone)]
pub struct ActionsClient {
    pillar: PillarClient,
}

impl ActionsClient {
    pub fn new(host: Arc<HostHandle>) -> Self {
        Self {
            pillar: PillarClient::new(host),
        }
    }

    async fn call(&self, command: Command) -> Result<Response, Failure> {
        self.pillar.request(command).await
    }

    async fn job_reply(&self, command: Command) -> Result<JobView, Failure> {
        match self.call(command).await? {
            Response::Job(job) => Ok(job),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    async fn ack(&self, command: Command) -> Result<(), Failure> {
        match self.call(command).await? {
            Response::Ack => Ok(()),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }
}

impl ActionsApi for ActionsClient {
    fn capabilities(&self) -> BoxFuture<'_, Result<ActionCapabilities, Failure>> {
        Box::pin(async move {
            match self.call(Command::Read(ReadCommand::Capabilities)).await? {
                Response::Capabilities(capabilities) => Ok(capabilities),
                other => Err(Failure::unexpected(PILLAR, &other)),
            }
        })
    }

    fn act(&self, request: ActRequest) -> BoxFuture<'_, Result<JobView, Failure>> {
        Box::pin(self.job_reply(Command::Act(request)))
    }

    fn job(&self, id: JobId) -> BoxFuture<'_, Result<JobView, Failure>> {
        Box::pin(self.job_reply(Command::Read(ReadCommand::Job { id })))
    }

    fn watched_job(&self, token: WatchToken) -> BoxFuture<'_, Result<Option<JobView>, Failure>> {
        Box::pin(async move {
            match self
                .call(Command::Read(ReadCommand::WatchedJob { token }))
                .await?
            {
                Response::WatchedJob(job) => Ok(job),
                other => Err(Failure::unexpected(PILLAR, &other)),
            }
        })
    }

    fn cancel_job(&self, id: JobId) -> BoxFuture<'_, Result<(), Failure>> {
        Box::pin(self.ack(Command::Configure(ConfigureCommand::CancelJob { id })))
    }

    fn cancel_watched_job(&self, token: WatchToken) -> BoxFuture<'_, Result<(), Failure>> {
        Box::pin(
            self.ack(Command::Configure(ConfigureCommand::CancelWatchedJob {
                token,
            })),
        )
    }
}
