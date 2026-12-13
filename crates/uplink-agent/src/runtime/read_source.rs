//! [`PillarReadSource`]: the local REST API's window onto the real pillar
//! read path.
//!
//! ## Why this cannot reach `Configure` or `Act`
//!
//! The HTTP layer hands this type a *resource name* - a string from an
//! untrusted socket - and nothing else. That name selects one entry from a
//! fixed table below, and each entry builds a `Command::Read(..)` value
//! written out in this file. No part of the request body, path or headers
//! becomes part of the command, so there is no input that could turn a read
//! into a write. A `Configure` command cannot be reached from here without
//! editing this file and deleting
//! [`tests::every_exposed_route_is_a_read_tier_command`].
//!
//! The `alerts` pillar is deliberately absent: its `ActionsLog` rows carry
//! notifier failure reasons, which is the one Read-tier surface the privilege
//! review flagged as secret-adjacent (finding F1). Rule 5 of the threat model
//! ("any new resource must expose Read-tier data only, and must not include
//! secrets, full URLs with query strings, or raw response bodies") applies to
//! every future addition here. `reachability` holds to it because the engine
//! redacts every service check URL when it builds a `TargetStatus`
//! (see `tests/read_tier_url_redaction.rs`).

use async_trait::async_trait;
use serde::Serialize;
use uplink_collectors::service::{BackendContext, SharedBackend};
use uplink_proto::pillar::PillarCommand;
use uplink_proto::{installs, network, reachability, resources};

use crate::local_api::ReadSource;

/// Resource names served by [`PillarReadSource`], in index order.
pub const RESOURCES: [&str; 4] = ["resources", "installs", "network", "reachability"];

/// Serves one fixed Read command per pillar over the same backends the IPC
/// dispatcher uses.
pub struct PillarReadSource {
    resources: SharedBackend<resources::Command, resources::Topic>,
    installs: SharedBackend<installs::Command, installs::Topic>,
    network: SharedBackend<network::Command, network::Topic>,
    reachability: SharedBackend<reachability::Command, reachability::Topic>,
}

impl PillarReadSource {
    pub fn new(
        resources: SharedBackend<resources::Command, resources::Topic>,
        installs: SharedBackend<installs::Command, installs::Topic>,
        network: SharedBackend<network::Command, network::Topic>,
        reachability: SharedBackend<reachability::Command, reachability::Topic>,
    ) -> Self {
        Self {
            resources,
            installs,
            network,
            reachability,
        }
    }

    /// The latest snapshot of one pillar. Unavailable or unimplemented
    /// pillars answer `None`, which the HTTP layer reports as `404` - the
    /// error is never forwarded, so a backend message cannot leak through.
    async fn fetch<C, T>(backend: &SharedBackend<C, T>, command: C) -> Option<String>
    where
        C: PillarCommand,
        C::Response: Serialize,
        T: uplink_proto::pillar::PillarTopic,
    {
        debug_assert_eq!(
            command.tier(),
            uplink_core::tier::PermissionTier::Read,
            "the local API must only ever issue Read-tier commands"
        );
        // `in_process` carries no peer: the command is built here rather than
        // taken from the caller, so there is no caller-supplied tier to check.
        match backend.handle(command, &BackendContext::in_process()).await {
            Ok(response) => match serde_json::to_string(&response) {
                Ok(json) => Some(json),
                Err(err) => {
                    tracing::warn!(%err, "local api response failed to serialise");
                    None
                }
            },
            Err(err) => {
                tracing::debug!(code = ?err.code, "local api read unavailable");
                None
            }
        }
    }
}

#[async_trait]
impl ReadSource for PillarReadSource {
    async fn get(&self, resource: &str) -> Option<String> {
        match resource {
            "resources" => {
                Self::fetch(
                    &self.resources,
                    resources::Command::Read(resources::ReadCommand::Snapshot),
                )
                .await
            }
            "installs" => {
                Self::fetch(
                    &self.installs,
                    installs::Command::Read(installs::ReadCommand::Inventory { source: None }),
                )
                .await
            }
            "network" => {
                Self::fetch(
                    &self.network,
                    network::Command::Read(network::ReadCommand::Live),
                )
                .await
            }
            "reachability" => {
                Self::fetch(
                    &self.reachability,
                    reachability::Command::Read(reachability::ReadCommand::Targets),
                )
                .await
            }
            _ => None,
        }
    }

    fn resources(&self) -> Vec<&'static str> {
        RESOURCES.to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use uplink_collectors::service::{PillarBackend, UnimplementedBackend};
    use uplink_core::tier::PermissionTier;
    use uplink_proto::error::RemoteError;
    use uplink_proto::pillar::PillarTopic;

    /// Every command this source can issue is Read tier. Swapping any of them
    /// for a `Configure` variant fails here (and trips the `debug_assert` in
    /// `fetch`), which is what keeps the HTTP surface read-only.
    #[test]
    fn every_exposed_route_is_a_read_tier_command() {
        assert_eq!(
            resources::Command::Read(resources::ReadCommand::Snapshot).tier(),
            PermissionTier::Read
        );
        assert_eq!(
            installs::Command::Read(installs::ReadCommand::Inventory { source: None }).tier(),
            PermissionTier::Read
        );
        assert_eq!(
            network::Command::Read(network::ReadCommand::Live).tier(),
            PermissionTier::Read
        );
        assert_eq!(
            reachability::Command::Read(reachability::ReadCommand::Targets).tier(),
            PermissionTier::Read
        );
    }

    /// Events carry host paths and device details, so like alerts they stay
    /// off the local HTTP surface.
    #[test]
    fn events_and_alerts_are_not_exposed() {
        assert!(!RESOURCES.contains(&"events"));
        assert!(!RESOURCES.contains(&"alerts"));
    }

    /// Entity actions are privileged and their jobs are caller-owned, so the
    /// local HTTP surface has no route to them.
    #[test]
    fn entity_actions_are_not_exposed() {
        assert!(!RESOURCES.contains(&uplink_proto::actions::PILLAR));
    }

    fn unimplemented<C: PillarCommand, T: PillarTopic>() -> SharedBackend<C, T> {
        Arc::new(UnimplementedBackend::<C, T>::default())
    }

    fn source_with(
        reachability: SharedBackend<reachability::Command, reachability::Topic>,
    ) -> PillarReadSource {
        PillarReadSource::new(
            unimplemented(),
            unimplemented(),
            unimplemented(),
            reachability,
        )
    }

    struct TargetsBackend;

    #[async_trait]
    impl PillarBackend for TargetsBackend {
        type Command = reachability::Command;
        type Topic = reachability::Topic;

        async fn handle(
            &self,
            command: reachability::Command,
            _ctx: &BackendContext,
        ) -> Result<reachability::Response, RemoteError> {
            assert_eq!(command.tier(), PermissionTier::Read, "read tier only");
            Ok(reachability::Response::Targets(vec![]))
        }

        async fn subscribe(
            &self,
            _topic: reachability::Topic,
            _ctx: &BackendContext,
        ) -> Result<tokio::sync::mpsc::Receiver<reachability::Event>, RemoteError> {
            unreachable!("the local API never subscribes")
        }
    }

    #[tokio::test]
    async fn known_resources_return_json_and_everything_else_is_absent() {
        let source = source_with(Arc::new(TargetsBackend));
        assert_eq!(
            source.get("reachability").await.as_deref(),
            Some("{\"Targets\":[]}")
        );
        // An unimplemented pillar is absent rather than an error body.
        assert_eq!(source.get("resources").await, None);
        // Nothing outside the table is routable - including a configure-shaped
        // name, which must never become a path to a write.
        for unknown in ["alerts", "agent", "", "Configure", "reachability/targets"] {
            assert_eq!(source.get(unknown).await, None, "{unknown} must not route");
        }
        assert_eq!(source.resources(), RESOURCES.to_vec());
    }
}
