//! Typed pillar message traits.
//!
//! Each pillar (agent, resources, installs, network, reachability, alerts,
//! ...) owns one module file in this crate that defines:
//!
//! - one command enum namespaced by permission tier, e.g.
//!   `enum Command { Read(ReadCommand), Configure(ConfigureCommand) }`,
//!   implementing [`PillarCommand`] (`tier()` is derived from the namespace
//!   variant, so a command can never silently change tier);
//! - optionally one topic enum implementing [`PillarTopic`] for server-push
//!   subscriptions.
//!
//! The envelope carries pillar bodies as opaque, pillar-tagged MessagePack
//! bytes, so adding a pillar never requires editing a shared enum: append
//! `pub mod <pillar>;` to `lib.rs` and register a matching service in the
//! agent (`uplink_agent::dispatch::PillarService`). See `agent.rs` for the
//! reference implementation.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uplink_core::tier::PermissionTier;

/// A pillar's request type. One implementation per pillar.
pub trait PillarCommand: Serialize + DeserializeOwned + Send + Sync + 'static {
    /// Stable pillar name used to route the request (e.g. `"network"`).
    const PILLAR: &'static str;

    /// Response type returned for every command of this pillar.
    type Response: Serialize + DeserializeOwned + Send + 'static;

    /// Permission tier this command belongs to. Must be derived from the
    /// tier namespace variant, never from runtime data.
    fn tier(&self) -> PermissionTier;

    /// How long the client waits for the answer. A command that legitimately
    /// takes longer than its tier suggests overrides this.
    fn reply_limit(&self) -> ReplyLimit {
        ReplyLimit::of_tier(self.tier())
    }
}

/// Which of the client's time limits applies to a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyLimit {
    /// Answered from memory or the database.
    Short,
    /// May wait for the user to approve it, for the network or for hardware.
    Long,
}

impl ReplyLimit {
    pub fn of_tier(tier: PermissionTier) -> Self {
        match tier {
            PermissionTier::Read => Self::Short,
            PermissionTier::Configure | PermissionTier::Act => Self::Long,
        }
    }
}

/// A pillar's subscription topic type. One implementation per pillar that
/// pushes events.
pub trait PillarTopic: Serialize + DeserializeOwned + Send + Sync + 'static {
    /// Stable pillar name; must match the pillar's [`PillarCommand::PILLAR`].
    const PILLAR: &'static str;

    /// Event type pushed for every topic of this pillar.
    type Event: Serialize + DeserializeOwned + Send + 'static;

    /// Permission tier required to subscribe. Subscriptions are reads.
    fn tier(&self) -> PermissionTier {
        PermissionTier::Read
    }
}

/// Uninhabited topic/event type for pillars that expose no subscriptions.
/// Deserialising it always fails, so any subscribe attempt is rejected as a
/// bad request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NoTopic {}

/// Pillar name reported by [`NoTopic`]; matches no real pillar.
pub const NO_TOPIC_PILLAR: &str = "*";

impl PillarTopic for NoTopic {
    const PILLAR: &'static str = NO_TOPIC_PILLAR;
    type Event = NoTopic;
}
