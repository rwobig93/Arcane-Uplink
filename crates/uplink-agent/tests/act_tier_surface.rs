//! Boundary test (privilege boundary review): the `Act` tier has exactly one
//! callable surface, the `actions` pillar. An `Act`-labelled envelope for any
//! other pillar is refused by the authorisation middleware *before* any
//! pillar lookup or body decode - for every pillar name and every caller
//! tier - and an `actions` `Act` request reaches the service only when the
//! caller is authorised for `Act` (Windows: SYSTEM or an elevated
//! administrator; Linux: the polkit action of its class).
//!
//! `updates` is covered like every other pillar: its Install command is
//! `Configure`-tier (see `updates_pillar.rs`), not an `Act`
//! exception.
//!
//! Complements `ipc_transport.rs`, which proves the same over a live transport
//! for the `agent` pillar only.
#![allow(clippy::unwrap_used)]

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
    // The earlier wire shape of the update install is gone, not re-tiered.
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
                    defaulted: None,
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

mod actions_pillar {
    use std::sync::Mutex;

    use super::*;
    use uplink_agent::actions::audit::{ActionAudit, AuditRecord};
    use uplink_agent::actions::{ActionPolicy, ActionsService, NullExecutor};
    use uplink_agent::authz::{
        GroupMembership, LinuxAuthorizer, PolkitAuthority, WindowsAuthorizer, POLKIT_ACTION_ACT,
        POLKIT_ACTION_INSPECT,
    };
    use uplink_agent::dispatch::ACT_PILLARS;
    use uplink_core::entity_policy::{OsFlavor, PathEnv};
    use uplink_proto::actions::{self, ActCommand, ActRequest, WatchToken};
    use uplink_proto::transport::UnixPeer;

    struct NoAudit;

    #[async_trait]
    impl ActionAudit for NoAudit {
        async fn record(&self, _record: AuditRecord) {}
    }

    fn dispatcher(authorizer: Arc<dyn Authorizer>) -> Dispatcher {
        let mut dispatcher = Dispatcher::new(authorizer);
        dispatcher
            .register(ActionsService::new(
                Arc::new(NullExecutor),
                ActionPolicy::new(PathEnv::windows(r"C:\Windows"), OsFlavor::Windows),
                Arc::new(NoAudit),
            ))
            .unwrap();
        dispatcher
    }

    fn windows(elevated: bool) -> RequestContext {
        RequestContext {
            peer: PeerCredentials::Windows(WindowsPeer {
                pid: 1,
                user_sid: "S-1-5-21-1-2-3-1001".into(),
                is_local_system: false,
                is_elevated_admin: elevated,
                is_interactive: true,
            }),
            protocol_version: 1,
        }
    }

    fn delete() -> ActCommand {
        ActCommand::DeletePaths(actions::DeletePaths {
            paths: vec![r"D:\scratch\a.txt".into()],
            acknowledge_warning: false,
        })
    }

    fn measure() -> ActCommand {
        ActCommand::MeasureTree(actions::MeasureTree {
            path: "/home".into(),
            depth: 1,
            top_files: 0,
        })
    }

    fn act(command: ActCommand, watch: Option<WatchToken>) -> Request {
        Request::from_command(&actions::Command::Act(ActRequest {
            command,
            watch,
            origin: actions::ActOrigin::Direct,
        }))
        .unwrap()
    }

    fn outcome(response: Response) -> Result<(), ErrorCode> {
        match response {
            Response::Ok { .. } => Ok(()),
            Response::Error(err) => Err(err.code),
            other => panic!("unexpected response {other:?}"),
        }
    }

    #[test]
    fn actions_is_the_only_act_pillar() {
        assert_eq!(ACT_PILLARS, &[actions::PILLAR]);
        assert!(!PILLAR_NAMES.contains(&actions::PILLAR));
        assert_eq!(
            actions::Command::Act(ActRequest::direct(delete())).tier(),
            PermissionTier::Act
        );
    }

    #[tokio::test]
    async fn an_unelevated_windows_caller_is_denied_with_or_without_a_watch_token() {
        let d = dispatcher(Arc::new(WindowsAuthorizer));
        for watch in [None, Some(WatchToken::generate())] {
            assert_eq!(
                outcome(
                    d.handle_request(&act(delete(), watch), &windows(false))
                        .await
                ),
                Err(ErrorCode::PermissionDenied)
            );
        }
        assert_eq!(
            outcome(d.handle_request(&act(delete(), None), &windows(true)).await),
            Ok(()),
            "an elevated administrator reaches the service"
        );
    }

    #[tokio::test]
    async fn the_unelevated_app_can_follow_and_cancel_a_watched_job() {
        let d = dispatcher(Arc::new(WindowsAuthorizer));
        let token = WatchToken::generate();
        for command in [
            actions::Command::Read(actions::ReadCommand::WatchedJob {
                token: token.clone(),
            }),
            actions::Command::Configure(actions::ConfigureCommand::CancelWatchedJob {
                token: token.clone(),
            }),
            actions::Command::Read(actions::ReadCommand::Capabilities),
        ] {
            let request = Request::from_command(&command).unwrap();
            assert_eq!(
                outcome(d.handle_request(&request, &windows(false)).await),
                Ok(()),
                "{command:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_read_label_on_an_act_body_is_a_tier_mismatch() {
        let d = dispatcher(Arc::new(FixedTier(PermissionTier::Act)));
        let mut smuggled = act(delete(), None);
        smuggled.tier = PermissionTier::Read;
        assert_eq!(
            outcome(d.handle_request(&smuggled, &ctx()).await),
            Err(ErrorCode::TierMismatch)
        );
        let subscribe = Subscribe {
            tier: PermissionTier::Act,
            pillar: actions::PILLAR.into(),
            topic: Vec::new(),
        };
        assert_eq!(
            d.open_subscription(&subscribe, &ctx())
                .await
                .unwrap_err()
                .code,
            ErrorCode::Unimplemented,
            "Act subscriptions never open, even for the actions pillar"
        );
    }

    struct Member;

    impl GroupMembership for Member {
        fn is_member(&self, _uid: u32, _primary_gid: u32, _group_gid: u32) -> bool {
            true
        }
    }

    #[derive(Default)]
    struct Polkit(Mutex<Vec<String>>);

    #[async_trait]
    impl PolkitAuthority for Polkit {
        async fn check_authorization(
            &self,
            action_id: &str,
            _subject: &UnixPeer,
        ) -> Result<bool, String> {
            self.0.lock().unwrap().push(action_id.to_string());
            Ok(true)
        }
    }

    #[tokio::test]
    async fn linux_asks_polkit_for_the_action_of_the_class() {
        let polkit = Arc::new(Polkit::default());
        let d = dispatcher(Arc::new(LinuxAuthorizer::new(
            990,
            Some(990),
            Arc::new(Member),
            Arc::clone(&polkit) as Arc<dyn PolkitAuthority>,
        )));
        let ctx = RequestContext {
            peer: PeerCredentials::Unix(UnixPeer {
                pid: Some(10),
                uid: 1000,
                gid: 1000,
                process_start_time: Some(20),
            }),
            protocol_version: 1,
        };
        d.handle_request(&act(measure(), None), &ctx).await;
        d.handle_request(&act(delete(), None), &ctx).await;
        assert_eq!(
            *polkit.0.lock().unwrap(),
            vec![
                POLKIT_ACTION_INSPECT.to_string(),
                POLKIT_ACTION_ACT.to_string()
            ]
        );
    }
}
