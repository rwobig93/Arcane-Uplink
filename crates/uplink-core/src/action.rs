//! Actions the alert dispatcher carries out: [`Action`] intentionally has a
//! single implemented variant.
//!
//! Privileged entity actions (ending a process, controlling a service,
//! deleting files) are not `Action` variants. They are started by a caller,
//! owned by that caller and long-running, and must never be reachable from
//! an alert rule, so they live in the `actions` IPC pillar
//! (`uplink_proto::actions`) instead.
//!
//! Future variants (design notes only - do NOT add as enum variants until the
//! corresponding feature is scheduled):
//! - `BlockApp { identity: crate::identity::AppIdentity }` - deny an app's
//!   network access via firewall rule.
//! - `Throttle { identity: crate::identity::AppIdentity, limit_bps: u64 }` -
//!   rate-limit an app's network traffic.
//! - `RunScript { path: std::path::PathBuf, args: Vec<String> }` - run a
//!   user-supplied remediation script.
//!
//! All future variants require [`crate::tier::PermissionTier::Act`] and a
//! stable [`crate::identity::AppIdentity`] to key enforcement on.

use serde::{Deserialize, Serialize};

/// An action the agent can carry out on behalf of a client request or an
/// alert rule. Only [`Action::Notify`] is implemented today.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    /// Send a notification through a previously configured channel (e.g.
    /// desktop toast, webhook). `channel_id` is an opaque identifier owned by
    /// the notifier configuration.
    Notify { channel_id: String },
}

/// Result of attempting to carry out an [`Action`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActionOutcome {
    Succeeded,
    Failed { reason: String },
}

/// Implemented by whatever component is responsible for carrying out
/// [`Action`]s (the agent's alert dispatcher today; a future enforcement
/// component later). Kept as a `tokio`-friendly async trait so notifiers that
/// perform network I/O (webhooks) don't block the caller.
#[async_trait::async_trait]
pub trait ActionHandler: Send + Sync {
    async fn handle(&self, action: &Action) -> ActionOutcome;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct AlwaysSucceeds;

    #[async_trait::async_trait]
    impl ActionHandler for AlwaysSucceeds {
        async fn handle(&self, _action: &Action) -> ActionOutcome {
            ActionOutcome::Succeeded
        }
    }

    #[tokio::test]
    async fn notify_action_round_trips_through_a_handler() {
        let handler = AlwaysSucceeds;
        let action = Action::Notify {
            channel_id: "desktop".to_string(),
        };
        let outcome = handler.handle(&action).await;
        assert_eq!(outcome, ActionOutcome::Succeeded);
    }

    #[test]
    fn action_serialises_as_tagged_enum() {
        let action = Action::Notify {
            channel_id: "webhook-1".to_string(),
        };
        let json = serde_json::to_string(&action).expect("serialise");
        assert!(json.contains("Notify"));
        assert!(json.contains("webhook-1"));
    }
}
