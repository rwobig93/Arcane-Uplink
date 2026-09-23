//! Boundary test (item 4-3, privilege boundary review): the `Act` tier has no
//! callable surface anywhere in the protocol, and an `Act`-labelled envelope is
//! refused by the authorisation middleware *before* any pillar lookup or body
//! decode - for every pillar name and every caller tier.
//!
//! `updates` is covered like every other pillar: its Install command is
//! `Configure`-tier (item 12-7, see `updates_pillar.rs`), not an `Act`
//! exception.
//!
//! Complements `ipc_transport.rs`, which proves the same over a live transport
//! for the `agent` pillar only.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;
use uplink_agent::authz::{Authorizer, AuthzDecision};
use uplink_agent::dispatch::{Dispatcher, RequestContext};
use uplink_core::tier::PermissionTier;
use uplink_proto::codec::FrameCodec;
use uplink_proto::envelope::{Request, Response, Subscribe};
use uplink_proto::error::ErrorCode;
use uplink_proto::pillar::PillarCommand;
use uplink_proto::transport::{PeerCredentials, WindowsPeer};
use uplink_proto::{agent, alerts, installs, network, reachability, resources, updates};

/// Every pillar the agent can register (see `runtime::pillars` plus the
/// built-in `agent` and `alerts` pillars), and one name that is not a pillar.
const PILLAR_NAMES: &[&str] = &[
    agent::PILLAR,
    resources::PILLAR,
    installs::PILLAR,
    network::PILLAR,
    reachability::PILLAR,
    alerts::PILLAR,
    updates::PILLAR,
    "not-a-pillar",
];

struct FixedTier(PermissionTier);

#[async_trait]
impl Authorizer for FixedTier {
    async fn admit(&self, _peer: &PeerCredentials) -> AuthzDecision {
        AuthzDecision::Allow
    }

    async fn authorize(&self, _peer: &PeerCredentials, required: PermissionTier) -> AuthzDecision {
        if self.0.satisfies(required) {
            AuthzDecision::Allow
        } else {
            AuthzDecision::deny(format!("fixed tier {:?} < {required:?}", self.0))
        }
    }
}

fn ctx() -> RequestContext {
    RequestContext {
        peer: PeerCredentials::Windows(WindowsPeer {
            pid: 1,
            user_sid: "S-1-5-21-1-2-3-1001".into(),
            is_local_system: true,
            is_elevated_admin: true,
            is_interactive: true,
        }),
        protocol_version: 1,
    }
}

fn error_code(response: Response) -> ErrorCode {
    match response {
        Response::Error(err) => err.code,
        other => panic!("Act-tier request must never be dispatched, got {other:?}"),
    }
}

/// No pillar command or topic enum has an `Act` namespace to decode into, so
/// no `Act`-tier operation can exist even if the middleware were bypassed.
#[test]
fn no_pillar_exposes_an_act_namespace() {
    macro_rules! assert_no_act_namespace {
        ($($module:ident),+ $(,)?) => {$(
            for shape in [json!({ "Act": {} }), json!({ "Act": null }), json!("Act")] {
                assert!(
                    serde_json::from_value::<$module::Command>(shape.clone()).is_err(),
                    "{} command decoded an Act namespace from {shape}",
                    $module::PILLAR
                );
            }
        )+};
    }
    assert_no_act_namespace!(
        agent,
        resources,
        installs,
        network,
        reachability,
        alerts,
        updates
    );
    // The 12-1 wire shape of the update install is gone, not re-tiered.
    assert!(serde_json::from_value::<updates::Command>(
        json!({ "Act": { "Install": { "version": "1.0.0" } } })
    )
    .is_err());
}

/// Tiers are derived from the namespace variant, so no real command claims
/// `Act`.
#[test]
fn no_real_command_derives_the_act_tier() {
    let commands: Vec<(&str, PermissionTier)> = vec![
        (
            agent::PILLAR,
            agent::Command::Read(agent::ReadCommand::Status).tier(),
        ),
        (
            agent::PILLAR,
            agent::Command::Configure(agent::ConfigureCommand::SetLogLevel {
                level: agent::LogLevel::Info,
            })
            .tier(),
        ),
        (
            resources::PILLAR,
            resources::Command::Read(resources::ReadCommand::Snapshot).tier(),
        ),
        (
            installs::PILLAR,
            installs::Command::Configure(installs::ConfigureCommand::Rescan).tier(),
        ),
        (
            network::PILLAR,
            network::Command::Read(network::ReadCommand::Live).tier(),
        ),
        (
            reachability::PILLAR,
            reachability::Command::Configure(reachability::ConfigureCommand::RunNow {
                target_id: "t1".into(),
            })
            .tier(),
        ),
        (
            alerts::PILLAR,
            alerts::Command::Configure(alerts::ConfigureCommand::TestChannel {
                channel_id: "c1".into(),
            })
            .tier(),
        ),
        (
            updates::PILLAR,
            updates::Command::Configure(updates::ConfigureCommand::Install {
                version: "1.0.0".into(),
            })
            .tier(),
        ),
    ];
    for (pillar, tier) in commands {
        assert_ne!(tier, PermissionTier::Act, "{pillar} derived the Act tier");
    }
}

/// An `Act`-labelled request or subscription is refused for every pillar name
/// and every caller tier - including a caller the authorizer grants `Act` (who
/// gets `Unimplemented`, never a dispatch) and a request whose body is
/// undecodable garbage or names a pillar that does not exist.
#[tokio::test]
async fn act_tier_requests_are_refused_for_every_pillar_and_caller() {
    let bodies: Vec<Vec<u8>> = vec![
        Vec::new(),
        vec![0xC1], // never a valid MessagePack value
        FrameCodec::encode(&agent::Command::Read(agent::ReadCommand::Status)).unwrap(),
        FrameCodec::encode(&resources::Command::Read(resources::ReadCommand::Snapshot)).unwrap(),
        FrameCodec::encode(&updates::Command::Configure(
            updates::ConfigureCommand::Install {
                version: "1.0.0".into(),
            },
        ))
        .unwrap(),
    ];

    for (caller, expected) in [
        (PermissionTier::Read, ErrorCode::PermissionDenied),
        (PermissionTier::Configure, ErrorCode::PermissionDenied),
        (PermissionTier::Act, ErrorCode::Unimplemented),
    ] {
        let dispatcher = Dispatcher::new(Arc::new(FixedTier(caller)));
        for pillar in PILLAR_NAMES {
            for body in &bodies {
                let request = Request {
                    tier: PermissionTier::Act,
                    pillar: (*pillar).to_string(),
                    body: body.clone(),
                };
                assert_eq!(
                    error_code(dispatcher.handle_request(&request, &ctx()).await),
                    expected,
                    "caller {caller:?} sending an Act request to '{pillar}'"
                );

                let subscribe = Subscribe {
                    tier: PermissionTier::Act,
                    pillar: (*pillar).to_string(),
                    topic: body.clone(),
                };
                let err = dispatcher
                    .open_subscription(&subscribe, &ctx())
                    .await
                    .expect_err("Act-tier subscriptions must never open");
                assert_eq!(
                    err.code, expected,
                    "caller {caller:?} subscribing at Act tier to '{pillar}'"
                );
            }
        }
    }
}
