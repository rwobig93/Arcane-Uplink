//! Item 5-4 step 3: the local REST API wired into the real runtime.
//!
//! Covers the wiring the unit tests cannot: that enabling the API is gated by
//! the `ConsentGate` at the `agent` pillar boundary, and that once enabled it
//! serves Read-tier data from the *registered pillar backend* over a loopback
//! socket while keeping every threat-model rule
//! (`docs/security/local-api-threat-model.md`).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use uplink_agent::agent_pillar::{AgentPillarService, AgentState, NoLogControl};
use uplink_agent::alerts::secrets::FileSecretStore;
use uplink_agent::authz::{Authorizer, AuthzDecision};
use uplink_agent::dispatch::{PillarService, RequestContext};
use uplink_agent::host::AgentHost;
use uplink_agent::local_api::control::LocalApiControl;
use uplink_agent::runtime::{LocalApiService, PillarFactories, Runtime, RuntimeConfig};
use uplink_collectors::service::{
    BackendContext, MemorySettingsStore, PillarBackend, PillarBuildContext, PillarParts,
};
use uplink_core::collector::{CollectorRegistry, PrivilegeMode};
use uplink_core::tier::PermissionTier;
use uplink_proto::agent::{Command, ConfigureCommand, LocalApiConfig, ReadCommand, Response};
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::pillar::PillarCommand;
use uplink_proto::reachability;
use uplink_proto::transport::{
    Endpoint, PeerCredentials, PlatformTransport, ServerTrust, TransportOptions, WindowsPeer,
};
use uplink_store::StoreConfig;

const TIMEOUT: Duration = Duration::from_secs(20);

/// A Windows peer is used on every host: `ConsentGate` matches on the peer
/// *credential kind*, not on the OS running the test, so the Windows consent
/// rule is deterministic here rather than depending on how `cargo test` was
/// launched (the reason `runtime_wiring.rs` seeds targets instead).
fn windows_peer(elevated: bool) -> PeerCredentials {
    PeerCredentials::Windows(WindowsPeer {
        pid: 42,
        user_sid: "S-1-5-21-1-2-3-1001".into(),
        is_local_system: false,
        is_elevated_admin: elevated,
        is_interactive: true,
    })
}

fn request_context(elevated: bool) -> RequestContext {
    RequestContext {
        peer: windows_peer(elevated),
        protocol_version: uplink_proto::handshake::PROTOCOL_VERSION,
    }
}

/// Serves one Read-tier reachability command, so the HTTP body below proves
/// data came through a registered pillar backend rather than a stub inside the
/// API itself.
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
        assert_eq!(
            command.tier(),
            PermissionTier::Read,
            "the local API must never reach this backend with a Configure command"
        );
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

struct ConfigureTier;

#[async_trait]
impl Authorizer for ConfigureTier {
    async fn admit(&self, _peer: &PeerCredentials) -> AuthzDecision {
        AuthzDecision::Allow
    }

    async fn authorize(&self, _peer: &PeerCredentials, required: PermissionTier) -> AuthzDecision {
        if PermissionTier::Configure.satisfies(required) {
            AuthzDecision::Allow
        } else {
            AuthzDecision::deny("configure tier only")
        }
    }
}

fn factories() -> PillarFactories {
    PillarFactories {
        resources: Box::new(|_: &PillarBuildContext, _| Ok(PillarParts::unimplemented())),
        installs: Box::new(|_: &PillarBuildContext, _| Ok(PillarParts::unimplemented())),
        network: Box::new(|_: &PillarBuildContext, _| Ok(PillarParts::unimplemented())),
        reachability: Box::new(|_: &PillarBuildContext, _| Ok(PillarParts::new(TargetsBackend))),
    }
}

/// A `LocalApiService` on throwaway storage, with no agent around it.
fn service(dir: &TempDir) -> Arc<LocalApiService> {
    Arc::new(LocalApiService::new(
        Arc::new(MemorySettingsStore::default()),
        Arc::new(FileSecretStore::new(dir.path().join("secrets.json"))),
        Arc::new(uplink_agent::runtime::PillarReadSource::new(
            Arc::new(uplink_collectors::service::UnimplementedBackend::default()),
            Arc::new(uplink_collectors::service::UnimplementedBackend::default()),
            Arc::new(uplink_collectors::service::UnimplementedBackend::default()),
            Arc::new(TargetsBackend),
        )),
    ))
}

fn enabled() -> LocalApiConfig {
    // Port 0 lets the OS pick, so tests never collide on a fixed port.
    LocalApiConfig {
        enabled: true,
        port: 0,
    }
}

/// One raw HTTP request against the running listener.
async fn http(address: std::net::SocketAddr, extra: &str) -> String {
    let mut stream = TcpStream::connect(address).await.expect("connects");
    let request = format!("GET /v1/reachability HTTP/1.1\r\nHost: 127.0.0.1\r\n{extra}\r\n");
    stream
        .write_all(request.as_bytes())
        .await
        .expect("writes request");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .await
        .expect("reads response");
    response
}

/// Enabling the API opens a listening socket in a LocalSystem process, so it
/// is `ConsentClass::Privileged` (finding F4; kept by item 20-13): an unelevated interactive
/// Windows caller is refused even though the tier check admitted them for
/// `Configure` - and crucially no socket is opened by the refused call.
#[tokio::test]
async fn enabling_the_local_api_without_consent_is_refused_and_opens_no_socket() {
    let dir = tempfile::tempdir().unwrap();
    let local_api = service(&dir);
    let pillar = AgentPillarService::new(
        Arc::new(AgentState::new(
            Arc::new(CollectorRegistry::new()),
            PrivilegeMode::Degraded,
        )),
        Arc::new(NoLogControl),
    )
    .with_local_api(Arc::clone(&local_api) as Arc<dyn LocalApiControl>);

    for command in [
        ConfigureCommand::SetLocalApi(enabled()),
        ConfigureCommand::RotateLocalApiToken,
    ] {
        let err = pillar
            .handle(Command::Configure(command.clone()), &request_context(false))
            .await
            .expect_err("an unelevated caller must not enable or re-key the local API");
        assert_eq!(err.code, ErrorCode::PermissionDenied, "{command:?}");
    }

    assert!(
        local_api.bound_address().is_none(),
        "a refused request must never leave a port open"
    );
    let view = local_api.view().await;
    assert!(!view.config.enabled, "the refused config was not persisted");
    assert!(!view.listening);
    assert!(!view.token_set, "no token was minted by a refused rotation");
}

/// The same commands from an elevated caller are allowed, the minted token is
/// returned exactly once, and no Read command can ever hand it back.
#[tokio::test]
async fn an_elevated_caller_enables_it_and_the_token_is_returned_only_once() {
    let dir = tempfile::tempdir().unwrap();
    let local_api = service(&dir);
    let pillar = AgentPillarService::new(
        Arc::new(AgentState::new(
            Arc::new(CollectorRegistry::new()),
            PrivilegeMode::Degraded,
        )),
        Arc::new(NoLogControl),
    )
    .with_local_api(Arc::clone(&local_api) as Arc<dyn LocalApiControl>);

    let Response::LocalApiToken(token) = pillar
        .handle(
            Command::Configure(ConfigureCommand::RotateLocalApiToken),
            &request_context(true),
        )
        .await
        .expect("an elevated caller may mint a token")
    else {
        panic!("expected a token response");
    };
    let token = token.0;
    assert!(token.len() >= uplink_agent::local_api::MIN_TOKEN_LEN);

    let Response::LocalApi(view) = pillar
        .handle(
            Command::Configure(ConfigureCommand::SetLocalApi(enabled())),
            &request_context(true),
        )
        .await
        .expect("an elevated caller may enable it")
    else {
        panic!("expected a local api view");
    };
    assert!(view.listening, "{:?}", view.problem);
    assert!(view.token_set);

    // The one Read command that exists reports a boolean, never the value -
    // and no response shape carries it back (write-only contract).
    let read = pillar
        .handle(
            Command::Read(ReadCommand::LocalApi),
            &request_context(false),
        )
        .await
        .expect("reading the state is Read tier");
    let rendered = format!("{read:?}");
    assert!(
        !rendered.contains(&token),
        "the stored token must never be readable back"
    );
    let Response::LocalApi(read_view) = read else {
        panic!("expected a local api view");
    };
    assert!(read_view.token_set && read_view.listening);

    local_api.shutdown().await;
}

/// End-to-end through the real `Runtime`: once enabled, the port serves
/// Read-tier data from the registered reachability backend, and every
/// threat-model rule holds on the wire.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_wired_runtime_serves_read_tier_data_and_keeps_the_threat_model_rules() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = StoreConfig::at_path(dir.path().join("store.db"));
    store.writer_batch.flush_interval = Duration::from_millis(20);
    let config = RuntimeConfig::at_store(PrivilegeMode::Degraded, store).without_update_checks();
    let secrets = Arc::new(FileSecretStore::new(dir.path().join("secrets.json")));
    let runtime = Runtime::open(config, secrets).await.unwrap();
    let endpoint = Endpoint::unique("local-api-wiring");
    let transport = PlatformTransport::new(TransportOptions {
        server_trust: ServerTrust::PrivilegedOrCurrentUser,
        unix_socket_group: None,
    });
    let running = runtime
        .start(
            AgentHost::builder().authorizer(Arc::new(ConfigureTier)),
            factories(),
            &transport,
            &endpoint,
        )
        .await
        .unwrap();

    let local_api = running.local_api();
    // Disabled by default: the runtime started without opening any port.
    assert!(local_api.bound_address().is_none());
    assert!(!local_api.view().await.config.enabled);

    let token = local_api.rotate_token().await.expect("mints a token");
    let view = local_api
        .set_config(enabled())
        .await
        .expect("enables the API");
    assert!(view.listening, "{:?}", view.problem);
    let address = local_api.bound_address().expect("bound");

    // T1: loopback only, never every interface.
    assert!(address.ip().is_loopback(), "bound {address}");

    // Serves the registered pillar backend's Read-tier response.
    let ok = http(address, &format!("Authorization: Bearer {token}\r\n")).await;
    assert!(ok.starts_with("HTTP/1.1 200 "), "{ok}");
    assert!(ok.contains("{\"Targets\":[]}"), "{ok}");
    // T3/T7: no CORS grant, and content is not sniffable.
    assert!(!ok.to_ascii_lowercase().contains("access-control-allow"));
    assert!(ok.contains("X-Content-Type-Options: nosniff"));

    // T2: no token, wrong token - refused, and never echoed back.
    let anonymous = http(address, "").await;
    assert!(anonymous.starts_with("HTTP/1.1 401 "), "{anonymous}");
    let wrong = http(
        address,
        &format!("Authorization: Bearer {}\r\n", "f".repeat(64)),
    )
    .await;
    assert!(wrong.starts_with("HTTP/1.1 401 "), "{wrong}");
    assert!(!wrong.contains(&token), "the token is never echoed");

    // T3: a browser-originated request is refused outright.
    let origin = http(
        address,
        &format!("Authorization: Bearer {token}\r\nOrigin: http://evil.example\r\n"),
    )
    .await;
    assert!(origin.starts_with("HTTP/1.1 403 "), "{origin}");

    // T4: read-only - no method other than GET/HEAD is accepted.
    let mut stream = TcpStream::connect(address).await.expect("connects");
    stream
        .write_all(
            format!(
                "POST /v1/reachability HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .expect("writes");
    let mut mutating = String::new();
    stream.read_to_string(&mut mutating).await.expect("reads");
    assert!(mutating.starts_with("HTTP/1.1 405 "), "{mutating}");

    // Shutting the runtime down closes the port.
    tokio::time::timeout(TIMEOUT, running.shutdown())
        .await
        .expect("shutdown completes")
        .expect("shutdown is clean");
    assert!(
        TcpStream::connect(address).await.is_err(),
        "the port must be closed after shutdown"
    );
}
