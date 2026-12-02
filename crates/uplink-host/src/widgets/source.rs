//! The slice of the host core the widget feed needs, as a trait so the feed
//! and the history seed can be tested without an agent connection.

use async_trait::async_trait;
use serde_json::Value;

use crate::ipc::pillars::{PillarError, PillarReply};
use crate::ipc::HostHandle;

#[async_trait]
pub trait PillarSource: Send + Sync + 'static {
    async fn request(&self, pillar: &str, command: Value) -> Result<PillarReply, PillarError>;

    /// Opens a subscription whose events reach the UI as pillar events keyed
    /// by the returned id. Must be called inside a tokio runtime.
    fn subscribe(&self, owner: &str, pillar: &str, topic: Value) -> Result<u64, PillarError>;

    fn unsubscribe(&self, id: u64) -> bool;
}

#[async_trait]
impl PillarSource for HostHandle {
    async fn request(&self, pillar: &str, command: Value) -> Result<PillarReply, PillarError> {
        HostHandle::request(self, pillar, command).await
    }

    fn subscribe(&self, owner: &str, pillar: &str, topic: Value) -> Result<u64, PillarError> {
        HostHandle::subscribe(self, owner, pillar, topic)
    }

    fn unsubscribe(&self, id: u64) -> bool {
        HostHandle::unsubscribe(self, id)
    }
}
