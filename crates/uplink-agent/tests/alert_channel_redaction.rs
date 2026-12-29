//! The alert channel fields that grant access - ntfy topic, the
//! path and credentials of an ntfy or Gotify server URL, the SMTP username -
//! never leave the wired agent at `Read` tier: not over IPC, and not over the
//! local REST API, which does not serve the `alerts` pillar at all.
//!
//! Keep-on-resave, replace and delivery with the real values are covered next
//! to the hub, in `alerts::service::tests`, where a notifier can reach a mock.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use uplink_agent::alerts::secrets::{FileSecretStore, SecretStore};
use uplink_agent::authz::{Authorizer, AuthzDecision};
use uplink_agent::host::AgentHost;
use uplink_agent::local_api::control::LocalApiControl;
use uplink_agent::runtime::read_source::RESOURCES;
use uplink_agent::runtime::{PillarFactories, Runtime, RuntimeConfig};
use uplink_collectors::service::{PillarBuildContext, PillarParts};
use uplink_core::collector::PrivilegeMode;
use uplink_core::tier::PermissionTier;
use uplink_proto::alerts::{ChannelConfig, ChannelKind, Command, ReadCommand, Response, SmtpTls};
use uplink_proto::client::{Connection, ConnectionConfig};
use uplink_proto::codec::FrameCodec;
use uplink_proto::transport::{
    Endpoint, PeerCredentials, PlatformTransport, ServerTrust, Transport, TransportOptions,
};
use uplink_store::StoreConfig;

const TIMEOUT: Duration = Duration::from_secs(20);
const TOPIC: &str = "XXTOPICXX";
const PATH_TOKEN: &str = "XXPATHTOKENXX";
const PASSWORD: &str = "XXPASSWORDXX";
const USERNAME: &str = "XXUSERNAMEXX";
const SECRETS: [&str; 4] = [TOPIC, PATH_TOKEN, PASSWORD, USERNAME];

/// Fails with the secret named when `rendered` carries any of them.
fn assert_no_secret(surface: &str, rendered: &str) {
    for secret in SECRETS {
        assert!(
            !rendered.contains(secret),
            "{surface} leaked `{secret}`: {rendered}"
        );
    }
}

fn channel(id: &str, kind: ChannelKind) -> ChannelConfig {
    ChannelConfig {
        id: id.into(),
        name: id.into(),
        enabled: true,
        kind,
    }
}

/// IP-literal hosts, so loading the channels never needs DNS. The
/// credentials URL is only reachable through storage: the guard refuses
/// embedded credentials on save.
fn seeded_channels() -> Vec<ChannelConfig> {
    vec![
        channel(
            "credentials",
            ChannelKind::Ntfy {
                server_url: format!("https://svc-user:{PASSWORD}@1.1.1.1/{PATH_TOKEN}"),
                server_url_set: false,
                topic: TOPIC.into(),
                topic_set: false,
            },
        ),
        channel(
            "relay",
            ChannelKind::Ntfy {
                server_url: format!("https://1.1.1.1:8443/{PATH_TOKEN}?auth={PASSWORD}"),
                server_url_set: false,
                topic: TOPIC.into(),
                topic_set: false,
            },
        ),
        channel(
            "gotify",
            ChannelKind::Gotify {
                server_url: format!("https://9.9.9.9/{PATH_TOKEN}"),
                server_url_set: false,
            },
        ),
        channel(
            "mail",
            ChannelKind::Smtp {
                host: "8.8.8.8".into(),
                port: 587,
                tls: SmtpTls::StartTls,
                username: Some(USERNAME.into()),
                username_set: false,
                from: "uplink@example.com".into(),
                to: vec!["me@example.com".into()],
                allow_private_networks: false,
            },
        ),
    ]
}

/// What each seeded channel must look like at `Read` tier.
fn expected_read_kinds() -> Vec<ChannelKind> {
    vec![
        ChannelKind::Ntfy {
            server_url: String::new(),
            server_url_set: true,
            topic: String::new(),
            topic_set: true,
        },
        ChannelKind::Ntfy {
            server_url: "https://1.1.1.1:8443".into(),
            server_url_set: true,
            topic: String::new(),
            topic_set: true,
        },
        ChannelKind::Gotify {
            server_url: "https://9.9.9.9".into(),
            server_url_set: true,
        },
        ChannelKind::Smtp {
            host: "8.8.8.8".into(),
            port: 587,
            tls: SmtpTls::StartTls,
            username: None,
            username_set: true,
            from: "uplink@example.com".into(),
            to: vec!["me@example.com".into()],
            allow_private_networks: false,
        },
    ]
}

struct ReadTier;

#[async_trait]
impl Authorizer for ReadTier {
    async fn admit(&self, _peer: &PeerCredentials) -> AuthzDecision {
        AuthzDecision::Allow
    }

    async fn authorize(&self, _peer: &PeerCredentials, required: PermissionTier) -> AuthzDecision {
        if PermissionTier::Read.satisfies(required) {
            AuthzDecision::Allow
        } else {
            AuthzDecision::deny("read tier only")
        }
    }
}

fn unimplemented_factories() -> PillarFactories {
    PillarFactories {
        resources: Box::new(|_: &PillarBuildContext, _| Ok(PillarParts::unimplemented())),
        installs: Box::new(|_: &PillarBuildContext, _| Ok(PillarParts::unimplemented())),
        network: Box::new(|_: &PillarBuildContext, _| Ok(PillarParts::unimplemented())),
        reachability: Box::new(|_: &PillarBuildContext, _| Ok(PillarParts::unimplemented())),
    }
}

async fn local_api_get(address: std::net::SocketAddr, token: &str, path: &str) -> String {
    let mut stream = TcpStream::connect(address).await.expect("connects");
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\n\r\n");
    stream.write_all(request.as_bytes()).await.expect("writes");
    let mut response = String::new();
    stream.read_to_string(&mut response).await.expect("reads");
    response
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_read_tier_surface_returns_a_channel_access_field() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = StoreConfig::at_path(dir.path().join("store.db"));
    store.writer_batch.flush_interval = Duration::from_millis(20);
    let config = RuntimeConfig::at_store(PrivilegeMode::Degraded, store).without_update_checks();
    // Seeded as a legacy settings file, which `Runtime::open` imports.
    std::fs::create_dir_all(&config.settings_dir).unwrap();
    std::fs::write(
        config.settings_dir.join("alerts.channels.msgpack"),
        FrameCodec::encode(&seeded_channels()).unwrap(),
    )
    .unwrap();
    let secrets = Arc::new(FileSecretStore::new(dir.path().join("secrets.json")));
    secrets.set("gotify", PASSWORD).unwrap();
    let runtime = Runtime::open(config, secrets).await.unwrap();
    let endpoint = Endpoint::unique("alert-channel-redaction");
    let transport = PlatformTransport::new(TransportOptions {
        server_trust: ServerTrust::PrivilegedOrCurrentUser,
        unix_socket_group: None,
    });
    let running = runtime
        .start(
            AgentHost::builder().authorizer(Arc::new(ReadTier)),
            unimplemented_factories(),
            &transport,
            &endpoint,
        )
        .await
        .unwrap();

    // IPC, as a caller holding only the Read tier.
    let stream = transport.connect(&endpoint).await.unwrap();
    let conn = Connection::establish(stream, &ConnectionConfig::default())
        .await
        .unwrap();
    let channels = conn
        .request(&Command::Read(ReadCommand::Channels))
        .await
        .expect("channels read over IPC");
    assert_no_secret("IPC Channels", &format!("{channels:?}"));
    let Response::Channels(views) = channels else {
        panic!("expected channels, got {channels:?}");
    };
    let kinds: Vec<ChannelKind> = views.iter().map(|view| view.config.kind.clone()).collect();
    assert_eq!(kinds, expected_read_kinds());
    assert!(views[2].secret_set, "the Gotify token is reported as set");
    drop(conn);

    // Local REST API: `alerts` is not a resource, and no resource carries a
    // channel field.
    let local_api = running.local_api();
    let token = local_api.rotate_token().await.expect("mints a token");
    let view = local_api
        .set_config(uplink_proto::agent::LocalApiConfig {
            enabled: true,
            port: 0,
        })
        .await
        .expect("enables the API");
    assert!(view.listening, "{:?}", view.problem);
    let address = local_api.bound_address().expect("bound");
    for path in ["/v1/alerts", "/v1/alerts/channels"] {
        let body = local_api_get(address, &token, path).await;
        assert!(body.starts_with("HTTP/1.1 404 "), "{path}: {body}");
        assert_no_secret(path, &body);
    }
    for resource in RESOURCES {
        let path = format!("/v1/{resource}");
        assert_no_secret(&path, &local_api_get(address, &token, &path).await);
    }

    tokio::time::timeout(TIMEOUT, running.shutdown())
        .await
        .expect("shutdown completes")
        .expect("shutdown is clean");
}
