//! The saved proxy setting in the real runtime: it is in use once the agent
//! has started, and no read over IPC or the local REST API returns the user
//! name or password.
#![allow(clippy::unwrap_used)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use uplink_agent::alerts::secrets::{FileSecretStore, SecretStore};
use uplink_agent::authz::{Authorizer, AuthzDecision};
use uplink_agent::host::AgentHost;
use uplink_agent::local_api::control::LocalApiControl;
use uplink_agent::runtime::proxy::LOGIN_KEY;
use uplink_agent::runtime::{PillarFactories, Runtime, RuntimeConfig};
use uplink_collectors::service::{PillarBuildContext, PillarParts};
use uplink_core::collector::PrivilegeMode;
use uplink_core::tier::PermissionTier;
use uplink_proto::agent::{
    Command, ConfigureCommand, LocalApiConfig, ProxyChange, ProxyConfig, ProxyMode, ProxyOrigin,
    ReadCommand, Response,
};
use uplink_proto::client::{Connection, ConnectionConfig};
use uplink_proto::codec::FrameCodec;
use uplink_proto::transport::{
    Endpoint, PeerCredentials, PlatformTransport, ServerTrust, Transport, TransportOptions,
};
use uplink_store::StoreConfig;

const TIMEOUT: Duration = Duration::from_secs(20);
const ADDRESS: &str = "http://127.0.0.1:9";
const USERNAME: &str = "svc-XXUSERXX";
const PASSWORD: &str = "XXPASSWORDXX";

struct ReadTier;

#[async_trait]
impl Authorizer for ReadTier {
    async fn admit(&self, _peer: &PeerCredentials) -> AuthzDecision {
        AuthzDecision::Allow
    }

    async fn authorize(&self, _peer: &PeerCredentials, required: PermissionTier) -> AuthzDecision {
        match PermissionTier::Read.satisfies(required) {
            true => AuthzDecision::Allow,
            false => AuthzDecision::deny("read tier only"),
        }
    }
}

fn factories() -> PillarFactories {
    PillarFactories {
        resources: Box::new(|_: &PillarBuildContext, _| Ok(PillarParts::unimplemented())),
        installs: Box::new(|_: &PillarBuildContext, _| Ok(PillarParts::unimplemented())),
        network: Box::new(|_: &PillarBuildContext, _| Ok(PillarParts::unimplemented())),
        reachability: Box::new(|_: &PillarBuildContext, _| Ok(PillarParts::unimplemented())),
    }
}

fn assert_no_secret(place: &str, text: &str) {
    for secret in [USERNAME, PASSWORD] {
        assert!(!text.contains(secret), "{place}: {text}");
    }
}

async fn local_api_get(address: SocketAddr, token: &str, path: &str) -> String {
    let mut stream = TcpStream::connect(address).await.unwrap();
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    response
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_starts_with_the_saved_proxy_and_no_read_reveals_the_login() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = StoreConfig::at_path(dir.path().join("store.db"));
    store.writer_batch.flush_interval = Duration::from_millis(20);
    let config = RuntimeConfig::at_store(PrivilegeMode::Degraded, store).without_update_checks();
    // Seeded as a settings file, which `Runtime::open` imports.
    let saved = ProxyConfig {
        mode: ProxyMode::Manual,
        address: ADDRESS.into(),
        bypass: vec!["example.net".into()],
    };
    std::fs::create_dir_all(&config.settings_dir).unwrap();
    std::fs::write(
        config.settings_dir.join("agent.proxy.msgpack"),
        FrameCodec::encode(&saved).unwrap(),
    )
    .unwrap();
    let secrets = Arc::new(FileSecretStore::new(dir.path().join("secrets.json")));
    let login = serde_json::json!({ "proxy": ADDRESS, "username": USERNAME, "password": PASSWORD });
    secrets.set(LOGIN_KEY, &login.to_string()).unwrap();
    let runtime = Runtime::open(config, secrets).await.unwrap();
    let endpoint = Endpoint::unique("proxy-setting");
    let transport = PlatformTransport::new(TransportOptions {
        server_trust: ServerTrust::PrivilegedOrCurrentUser,
        unix_socket_group: None,
    });
    let running = runtime
        .start(
            AgentHost::builder().authorizer(Arc::new(ReadTier)),
            factories(),
            &transport,
            &endpoint,
        )
        .await
        .unwrap();

    let stream = transport.connect(&endpoint).await.unwrap();
    let conn = Connection::establish(stream, &ConnectionConfig::default())
        .await
        .unwrap();
    let reply = conn
        .request(&Command::Read(ReadCommand::Proxy))
        .await
        .unwrap();
    assert_no_secret("IPC", &format!("{reply:?}"));
    let Response::Proxy(view) = reply else {
        panic!("expected the proxy, got {reply:?}");
    };
    assert_eq!(view.config, saved);
    assert!(view.username_set && view.password_set);
    let used = view.https.expect("the saved proxy is in use");
    assert_eq!(used.address.as_deref(), Some(ADDRESS));
    assert!(used.signs_in);
    assert_eq!(used.origin, ProxyOrigin::Setting);
    for command in [
        ConfigureCommand::SetProxy(ProxyChange::default()),
        ConfigureCommand::TestProxy,
    ] {
        conn.request(&Command::Configure(command))
            .await
            .expect_err("the read tier changes and tests nothing");
    }
    drop(conn);

    let local_api = running.local_api();
    let token = local_api.rotate_token().await.unwrap();
    local_api
        .set_config(LocalApiConfig {
            enabled: true,
            port: 0,
        })
        .await
        .unwrap();
    let address = local_api.bound_address().expect("bound");
    for path in ["/v1/agent", "/v1/proxy", "/v1/agent/proxy"] {
        let body = local_api_get(address, &token, path).await;
        assert!(body.starts_with("HTTP/1.1 404 "), "{path}: {body}");
    }
    for resource in ["resources", "installs", "network", "reachability"] {
        let path = format!("/v1/{resource}");
        assert_no_secret(&path, &local_api_get(address, &token, &path).await);
    }

    tokio::time::timeout(TIMEOUT, running.shutdown())
        .await
        .expect("shutdown completes")
        .expect("shutdown is clean");
}
