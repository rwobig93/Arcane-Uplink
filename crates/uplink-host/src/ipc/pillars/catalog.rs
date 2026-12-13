//! Typed view of every pillar for the JSON bridge: decodes frontend JSON into
//! the pillar's `Command`/`Topic` (validating shape and deriving the tier) and
//! forwards typed calls to the agent.

use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::Arc;

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::mpsc;
use uplink_core::tier::PermissionTier;
use uplink_proto::client::Connection;
use uplink_proto::pillar::{NoTopic, PillarCommand, PillarTopic};
use uplink_proto::{
    actions, agent, alerts, events, installs, network, reachability, resources, updates,
};

use super::PillarError;

const AGENT_EVENT_BUFFER: usize = 16;

#[async_trait]
pub trait CatalogEntry: Send + Sync {
    fn command_tier(&self, command: &Value) -> Result<PermissionTier, PillarError>;
    fn topic_tier(&self, topic: &Value) -> Result<PermissionTier, PillarError>;
    async fn agent_request(
        &self,
        connection: &Connection,
        command: Value,
    ) -> Result<Value, PillarError>;
    async fn agent_subscribe(
        &self,
        connection: &Connection,
        topic: Value,
    ) -> Result<mpsc::Receiver<Value>, PillarError>;
}

struct Typed<C, T>(PhantomData<fn() -> (C, T)>);

pub fn decode<V: DeserializeOwned>(value: &Value) -> Result<V, PillarError> {
    V::deserialize(value).map_err(|err| PillarError::BadRequest {
        message: err.to_string(),
    })
}

pub fn encode<V: serde::Serialize>(value: &V) -> Result<Value, PillarError> {
    serde_json::to_value(value).map_err(|err| PillarError::Failed {
        message: err.to_string(),
    })
}

#[async_trait]
impl<C: PillarCommand, T: PillarTopic> CatalogEntry for Typed<C, T>
where
    T::Event: Sync,
{
    fn command_tier(&self, command: &Value) -> Result<PermissionTier, PillarError> {
        decode::<C>(command).map(|command| command.tier())
    }

    fn topic_tier(&self, topic: &Value) -> Result<PermissionTier, PillarError> {
        decode::<T>(topic).map(|topic| topic.tier())
    }

    async fn agent_request(
        &self,
        connection: &Connection,
        command: Value,
    ) -> Result<Value, PillarError> {
        let response = connection.request(&decode::<C>(&command)?).await?;
        encode(&response)
    }

    async fn agent_subscribe(
        &self,
        connection: &Connection,
        topic: Value,
    ) -> Result<mpsc::Receiver<Value>, PillarError> {
        let mut subscription = connection.subscribe(&decode::<T>(&topic)?).await?;
        let (tx, rx) = mpsc::channel(AGENT_EVENT_BUFFER);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = tx.closed() => break,
                    next = subscription.next() => match next {
                        Some(Ok(event)) => {
                            let Ok(value) = encode(&event) else { continue };
                            if tx.send(value).await.is_err() {
                                break;
                            }
                        }
                        Some(Err(_)) => continue,
                        None => break,
                    },
                }
            }
        });
        Ok(rx)
    }
}

/// Every pillar known to `uplink-proto`, keyed by pillar name.
#[derive(Clone)]
pub struct PillarCatalog {
    entries: Arc<HashMap<&'static str, Arc<dyn CatalogEntry>>>,
}

impl Default for PillarCatalog {
    fn default() -> Self {
        fn entry<C: PillarCommand, T: PillarTopic>() -> (&'static str, Arc<dyn CatalogEntry>)
        where
            T::Event: Sync,
        {
            (C::PILLAR, Arc::new(Typed::<C, T>(PhantomData)))
        }
        Self {
            entries: Arc::new(HashMap::from([
                entry::<actions::Command, NoTopic>(),
                entry::<agent::Command, agent::Topic>(),
                entry::<alerts::Command, alerts::Topic>(),
                entry::<events::Command, events::Topic>(),
                entry::<installs::Command, installs::Topic>(),
                entry::<network::Command, network::Topic>(),
                entry::<reachability::Command, reachability::Topic>(),
                entry::<resources::Command, resources::Topic>(),
                entry::<updates::Command, updates::Topic>(),
            ])),
        }
    }
}

impl PillarCatalog {
    pub fn get(&self, pillar: &str) -> Result<Arc<dyn CatalogEntry>, PillarError> {
        self.entries
            .get(pillar)
            .cloned()
            .ok_or_else(|| PillarError::UnknownPillar {
                pillar: pillar.to_string(),
            })
    }
}
