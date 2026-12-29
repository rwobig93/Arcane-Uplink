//! Channel fields that grant access are encrypted at rest. A
//! plaintext channel list written by an older build is re-encrypted when the
//! wired agent loads it, the raw SQLite settings row then holds none of the
//! values, and the next start opens them again unchanged.
//!
//! Tampering, wrong and missing keys are covered next to the cipher, in
//! `alerts::channel_cipher::tests` and `alerts::service::tests`.
#![allow(clippy::unwrap_used)]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use uplink_agent::alerts::channel_cipher::{ChannelFieldCipher, DATA_KEY_ENTRY};
use uplink_agent::alerts::secrets::{FileSecretStore, SecretStore};
use uplink_agent::host::AgentHost;
use uplink_agent::runtime::{PillarFactories, Runtime, RuntimeConfig};
use uplink_collectors::service::{PillarBuildContext, PillarParts};
use uplink_core::collector::PrivilegeMode;
use uplink_proto::alerts::{ChannelConfig, ChannelKind, SmtpTls};
use uplink_proto::codec::FrameCodec;
use uplink_proto::transport::{Endpoint, PlatformTransport, ServerTrust, TransportOptions};
use uplink_store::StoreConfig;

const TIMEOUT: Duration = Duration::from_secs(20);
const TOPIC: &str = "XXTOPICXX";
const PATH_TOKEN: &str = "XXPATHTOKENXX";
const USERNAME: &str = "XXUSERNAMEXX";

fn legacy_channels() -> Vec<ChannelConfig> {
    let channel = |id: &str, kind| ChannelConfig {
        id: id.into(),
        name: id.into(),
        enabled: true,
        kind,
    };
    vec![
        channel(
            "push",
            ChannelKind::Ntfy {
                server_url: format!("https://1.1.1.1/{PATH_TOKEN}"),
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

fn unimplemented_factories() -> PillarFactories {
    PillarFactories {
        resources: Box::new(|_: &PillarBuildContext, _| Ok(PillarParts::unimplemented())),
        installs: Box::new(|_: &PillarBuildContext, _| Ok(PillarParts::unimplemented())),
        network: Box::new(|_: &PillarBuildContext, _| Ok(PillarParts::unimplemented())),
        reachability: Box::new(|_: &PillarBuildContext, _| Ok(PillarParts::unimplemented())),
    }
}

/// Starts and stops the wired agent once, so the alerts hub loads and saves.
async fn start_and_stop(config: RuntimeConfig, secrets: Arc<dyn SecretStore>) {
    let runtime = Runtime::open(config, secrets).await.unwrap();
    let transport = PlatformTransport::new(TransportOptions {
        server_trust: ServerTrust::PrivilegedOrCurrentUser,
        unix_socket_group: None,
    });
    let running = runtime
        .start(
            AgentHost::builder(),
            unimplemented_factories(),
            &transport,
            &Endpoint::unique("alert-channel-encryption"),
        )
        .await
        .unwrap();
    tokio::time::timeout(TIMEOUT, running.shutdown())
        .await
        .expect("shutdown completes")
        .expect("shutdown is clean");
}

/// The raw `settings` row value for the channel list.
fn raw_channels_row(db: &Path) -> Vec<u8> {
    rusqlite::Connection::open(db)
        .unwrap()
        .query_row(
            "SELECT value FROM settings WHERE key = 'alerts.channels'",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_plaintext_channels_are_re_encrypted_on_load_and_open_again() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = StoreConfig::at_path(dir.path().join("store.db"));
    store.writer_batch.flush_interval = Duration::from_millis(20);
    let db = store.db_path.clone();
    let config = RuntimeConfig::at_store(PrivilegeMode::Degraded, store).without_update_checks();
    std::fs::create_dir_all(&config.settings_dir).unwrap();
    std::fs::write(
        config.settings_dir.join("alerts.channels.msgpack"),
        FrameCodec::encode(&legacy_channels()).unwrap(),
    )
    .unwrap();
    let secrets: Arc<dyn SecretStore> =
        Arc::new(FileSecretStore::new(dir.path().join("secrets.json")));

    start_and_stop(config.clone(), secrets.clone()).await;
    let raw = raw_channels_row(&db);
    let rendered = String::from_utf8_lossy(&raw);
    for plaintext in [TOPIC, PATH_TOKEN, USERNAME] {
        assert!(!rendered.contains(plaintext), "`{plaintext}` still stored");
    }
    assert_eq!(rendered.matches("enc:v1:").count(), 4);
    assert!(secrets.get(DATA_KEY_ENTRY).unwrap().is_some());

    // A second start opens the ciphertext and has nothing left to migrate.
    start_and_stop(config, secrets.clone()).await;
    assert_eq!(raw_channels_row(&db), raw, "no rewrite without a change");
    let stored: Vec<ChannelConfig> = FrameCodec::decode(&raw).unwrap();
    let opened = ChannelFieldCipher::load(secrets).open_all(stored);
    assert!(opened.unreadable.is_empty() && !opened.needs_reseal);
    assert_eq!(opened.open, legacy_channels());
}
