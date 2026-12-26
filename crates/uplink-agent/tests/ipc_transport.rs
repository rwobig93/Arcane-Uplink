//! End-to-end protocol tests over the real OS transport (named pipe on
//! Windows, Unix socket on Linux) against an in-process agent host.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::AsyncReadExt;
use uplink_agent::authz::{platform_authorizer, Authorizer, AuthzDecision};
use uplink_agent::host::{AgentHost, RunningAgent};
#[cfg(windows)]
use uplink_core::collector::{Collector, CollectorError, CollectorHealth, PrivilegeMode};
use uplink_core::tier::PermissionTier;
use uplink_proto::agent;
use uplink_proto::client::{ClientError, Connection, ConnectionConfig};
use uplink_proto::codec::FrameCodec;
use uplink_proto::envelope::{Envelope, Message, Request, Response, Subscribe};
use uplink_proto::error::ErrorCode;
use uplink_proto::handshake::{
    client_handshake, ClientHello, HandshakeError, HandshakeRejection, PREVIOUS_PROTOCOL_VERSION,
    PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS,
};
use uplink_proto::transport::{
    Endpoint, PeerCredentials, PlatformTransport, ServerTrust, Transport, TransportOptions,
};

const TIMEOUT: Duration = Duration::from_secs(10);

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

struct RejectAll;

#[async_trait]
impl Authorizer for RejectAll {
    async fn admit(&self, _peer: &PeerCredentials) -> AuthzDecision {
        AuthzDecision::deny("not allowed")
    }

    async fn authorize(&self, _peer: &PeerCredentials, _required: PermissionTier) -> AuthzDecision {
        AuthzDecision::deny("not allowed")
    }
}

fn dev_transport() -> PlatformTransport {
    PlatformTransport::new(TransportOptions {
        server_trust: ServerTrust::PrivilegedOrCurrentUser,
        unix_socket_group: None,
    })
}

async fn start_agent(authorizer: Arc<dyn Authorizer>, tag: &str) -> (RunningAgent, Endpoint) {
    let endpoint = Endpoint::unique(tag);
    let host = AgentHost::builder().authorizer(authorizer).build().unwrap();
    let running = host.start(&dev_transport(), &endpoint).await.unwrap();
    (running, endpoint)
}

async fn connect(endpoint: &Endpoint) -> Connection {
    let stream = dev_transport().connect(endpoint).await.unwrap();
    Connection::establish(stream, &ConnectionConfig::default())
        .await
        .unwrap()
}

fn status_command() -> agent::Command {
    agent::Command::Read(agent::ReadCommand::Status)
}

async fn assert_status_works(conn: &Connection) {
    let response = tokio::time::timeout(TIMEOUT, conn.request(&status_command()))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(response, agent::Response::Status(_)));
}

fn remote_code(err: &ClientError) -> ErrorCode {
    err.remote()
        .unwrap_or_else(|| panic!("expected a remote rejection, got {err:?}"))
        .code
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_response_and_subscription_push_round_trip() {
    let (running, endpoint) =
        start_agent(Arc::new(FixedTier(PermissionTier::Read)), "roundtrip").await;
    let conn = connect(&endpoint).await;
    assert_eq!(conn.protocol_version(), PROTOCOL_VERSION);

    match conn.request(&status_command()).await.unwrap() {
        agent::Response::Status(status) => {
            assert_eq!(status.protocol_version, PROTOCOL_VERSION);
            assert!(!status.paused);
        }
        other => panic!("unexpected response {other:?}"),
    }

    let mut subscription = conn
        .subscribe(&agent::Topic::Status { interval_ms: 1 })
        .await
        .unwrap();
    for _ in 0..2 {
        let event = tokio::time::timeout(TIMEOUT, subscription.next())
            .await
            .expect("pushed event within timeout")
            .expect("stream open")
            .expect("event decodes");
        assert!(matches!(event, agent::Event::Status(_)));
    }
    subscription.unsubscribe().await.unwrap();

    // Concurrent requests are multiplexed on one connection.
    let results = futures_join(&conn).await;
    assert!(results
        .iter()
        .all(|r| matches!(r, Ok(agent::Response::Status(_)))));

    drop(conn);
    running.shutdown().await.unwrap();
}

async fn futures_join(conn: &Connection) -> Vec<Result<agent::Response, ClientError>> {
    let tasks: Vec<_> = (0..8)
        .map(|_| {
            let conn = conn.clone();
            tokio::spawn(async move { conn.request(&status_command()).await })
        })
        .collect();
    let mut results = Vec::new();
    for task in tasks {
        results.push(task.await.unwrap());
    }
    results
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn protocol_version_mismatch_and_bad_magic_are_rejected_then_closed() {
    let (running, endpoint) =
        start_agent(Arc::new(FixedTier(PermissionTier::Act)), "version").await;

    for (hello, expected) in [
        (
            ClientHello {
                supported_versions: vec![PROTOCOL_VERSION + 100],
                ..ClientHello::new("future-ui")
            },
            HandshakeRejection::VersionMismatch,
        ),
        (
            ClientHello {
                magic: "not-uplink".into(),
                ..ClientHello::new("stranger")
            },
            HandshakeRejection::BadMagic,
        ),
    ] {
        let mut stream = dev_transport().connect(&endpoint).await.unwrap();
        let err = client_handshake(&mut stream, &hello).await.unwrap_err();
        match err {
            HandshakeError::Rejected {
                reason,
                server_supported,
            } => {
                assert_eq!(reason, expected);
                assert_eq!(server_supported, SUPPORTED_PROTOCOL_VERSIONS.to_vec());
            }
            other => panic!("expected rejection, got {other:?}"),
        }
        let mut buf = [0u8; 1];
        let read = tokio::time::timeout(TIMEOUT, stream.read(&mut buf))
            .await
            .unwrap();
        assert!(
            matches!(read, Ok(0) | Err(_)),
            "agent must close after rejecting"
        );
    }
    running.shutdown().await.unwrap();
}

/// An app one protocol version behind connects and is answered on its version.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_previous_version_client_connects_and_is_answered_on_its_version() {
    let (running, endpoint) =
        start_agent(Arc::new(FixedTier(PermissionTier::Read)), "previous").await;
    let mut stream = dev_transport().connect(&endpoint).await.unwrap();
    let hello = ClientHello {
        supported_versions: vec![PREVIOUS_PROTOCOL_VERSION],
        ..ClientHello::new("previous-ui")
    };
    let negotiated = client_handshake(&mut stream, &hello).await.unwrap();
    assert_eq!(negotiated.version, PREVIOUS_PROTOCOL_VERSION);

    let codec = FrameCodec::default();
    let request = Request::from_command(&status_command()).unwrap();
    let envelope = Envelope::with_version(PREVIOUS_PROTOCOL_VERSION, 1, Message::Request(request));
    codec.write_message(&mut stream, &envelope).await.unwrap();
    let reply: Envelope = tokio::time::timeout(TIMEOUT, codec.read_message(&mut stream))
        .await
        .unwrap()
        .unwrap()
        .expect("a reply");

    assert_eq!(reply.version, PREVIOUS_PROTOCOL_VERSION);
    assert_eq!(reply.id, 1);
    match reply.message {
        Message::Response(Response::Ok { body }) => {
            let status: agent::Response = FrameCodec::decode(&body).unwrap();
            assert!(matches!(status, agent::Response::Status(_)));
        }
        other => panic!("unexpected reply {other:?}"),
    }
    drop(stream);
    running.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unauthorised_peer_is_rejected_at_the_handshake() {
    let (running, endpoint) = start_agent(Arc::new(RejectAll), "unauthorised").await;
    let stream = dev_transport().connect(&endpoint).await.unwrap();
    let err = Connection::establish(stream, &ConnectionConfig::default())
        .await
        .err()
        .unwrap();
    assert!(
        matches!(
            err,
            ClientError::Handshake(HandshakeError::Rejected {
                reason: HandshakeRejection::Unauthorized,
                ..
            })
        ),
        "{err:?}"
    );
    running.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn insufficient_tier_is_rejected_and_connection_stays_usable() {
    let (running, endpoint) = start_agent(Arc::new(FixedTier(PermissionTier::Read)), "tier").await;
    let conn = connect(&endpoint).await;
    let err = conn
        .request(&agent::Command::Configure(
            agent::ConfigureCommand::SetLogLevel {
                level: agent::LogLevel::Debug,
            },
        ))
        .await
        .unwrap_err();
    assert_eq!(remote_code(&err), ErrorCode::PermissionDenied);

    // A Configure body labelled Read is caught as a tier mismatch.
    let mut smuggled = Request::from_command(&agent::Command::Configure(
        agent::ConfigureCommand::SetLogLevel {
            level: agent::LogLevel::Trace,
        },
    ))
    .unwrap();
    smuggled.tier = PermissionTier::Read;
    assert_eq!(
        remote_code(&conn.request_raw(smuggled).await.unwrap_err()),
        ErrorCode::TierMismatch
    );

    assert_status_works(&conn).await;
    running.shutdown().await.unwrap();
}

async fn assert_act_rejected(conn: &Connection, expected: Option<ErrorCode>) {
    let mut request = Request::from_command(&status_command()).unwrap();
    request.tier = PermissionTier::Act;
    let err = tokio::time::timeout(TIMEOUT, conn.request_raw(request))
        .await
        .expect("no hang")
        .expect_err("Act must never succeed");
    let code = remote_code(&err);

    let mut subscribe = Subscribe::from_topic(&agent::Topic::Status { interval_ms: 1000 }).unwrap();
    subscribe.tier = PermissionTier::Act;
    let sub_err = tokio::time::timeout(TIMEOUT, conn.subscribe_raw::<agent::Event>(subscribe))
        .await
        .expect("no hang")
        .err()
        .expect("Act subscription must never succeed");
    assert_eq!(remote_code(&sub_err), code);

    match expected {
        Some(expected) => assert_eq!(code, expected),
        None => assert!(
            matches!(code, ErrorCode::PermissionDenied | ErrorCode::Unimplemented),
            "{code:?}"
        ),
    }
    assert_status_works(conn).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn act_tier_is_rejected_cleanly_for_every_client() {
    for (tier, expected) in [
        (PermissionTier::Read, ErrorCode::PermissionDenied),
        (PermissionTier::Configure, ErrorCode::PermissionDenied),
        (PermissionTier::Act, ErrorCode::Unimplemented),
    ] {
        let (running, endpoint) = start_agent(Arc::new(FixedTier(tier)), "act").await;
        let conn = connect(&endpoint).await;
        assert_act_rejected(&conn, Some(expected)).await;
        drop(conn);
        running.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn act_tier_is_rejected_with_the_real_platform_authorizer() {
    // Windows: token groups of the test process; Linux: SO_PEERCRED + polkit
    // (no system bus in CI containers, so Act is denied). Either way the
    // outcome is a clean PermissionDenied/Unimplemented, never success.
    let (running, endpoint) = start_agent(platform_authorizer(None), "act-real").await;
    let conn = connect(&endpoint).await;
    assert_act_rejected(&conn, None).await;
    drop(conn);
    running.shutdown().await.unwrap();
}

/// Counts samples from the moment the agent starts it.
#[cfg(windows)]
#[derive(Default)]
struct Sampler {
    samples: Arc<std::sync::atomic::AtomicU32>,
}

#[cfg(windows)]
#[async_trait]
impl Collector for Sampler {
    fn name(&self) -> &str {
        "test.sampler"
    }

    fn privilege_mode(&self) -> PrivilegeMode {
        PrivilegeMode::Degraded
    }

    async fn start(&self) -> Result<(), CollectorError> {
        let samples = Arc::clone(&self.samples);
        tokio::spawn(async move {
            loop {
                samples.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        Ok(())
    }

    async fn stop(&self) -> Result<(), CollectorError> {
        Ok(())
    }

    fn health(&self) -> CollectorHealth {
        CollectorHealth::Healthy
    }
}

#[cfg(windows)]
fn ipc_health(running: &RunningAgent) -> Option<CollectorHealth> {
    running
        .state()
        .status(PROTOCOL_VERSION)
        .collectors
        .into_iter()
        .find(|collector| collector.name == "ipc")
        .map(|collector| collector.health)
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_taken_pipe_name_does_not_stop_the_agent_and_is_bound_once_free() {
    let endpoint = Endpoint::unique("taken");
    let holder = dev_transport().bind(&endpoint).unwrap();
    let sampler = Sampler::default();
    let samples = Arc::clone(&sampler.samples);
    let host = AgentHost::builder()
        .collector(Arc::new(sampler))
        .authorizer(Arc::new(FixedTier(PermissionTier::Read)))
        .build()
        .unwrap();
    let running = host.start(&dev_transport(), &endpoint).await.unwrap();

    tokio::time::timeout(TIMEOUT, async {
        while samples.load(std::sync::atomic::Ordering::SeqCst) < 3 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("samples while the name is taken");
    assert!(matches!(
        ipc_health(&running),
        Some(CollectorHealth::Unavailable { .. })
    ));

    drop(holder);
    tokio::time::timeout(TIMEOUT, async {
        while ipc_health(&running) != Some(CollectorHealth::Healthy) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("binds once the name is free");
    assert_status_works(&connect(&endpoint).await).await;
    running.shutdown().await.unwrap();
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutting_down_does_not_wait_for_a_taken_pipe_name() {
    let endpoint = Endpoint::unique("taken-stop");
    let _holder = dev_transport().bind(&endpoint).unwrap();
    let host = AgentHost::builder().build().unwrap();
    let running = host.start(&dev_transport(), &endpoint).await.unwrap();

    tokio::time::timeout(Duration::from_secs(2), running.shutdown())
        .await
        .expect("stops while retrying")
        .unwrap();
}
