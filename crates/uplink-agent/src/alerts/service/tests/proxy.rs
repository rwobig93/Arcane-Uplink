//! Channels behind a proxy: saving, sending, and a setting that changes while
//! the agent runs.

use uplink_core::net_guard::{NetGuard, ProxyRouter, ProxySetting};

use super::*;
use crate::test_proxy::{Names, RecordingProxy};

const HOOK: &str = "https://hooks.example.com/T0/secret";

async fn strict_hub(
    temp: &TempStore,
    settings: Arc<dyn SettingsStore>,
    proxy: &ProxyRouter,
    names: Arc<Names>,
) -> Arc<AlertsHub> {
    let guard = NetGuard::strict().with_resolver(names);
    let clients = HttpClients::system().with_proxy(proxy.clone());
    let sender = HttpSender::with_guard_and_clients(guard, clients).expect("sender");
    AlertsHub::load_with_sender(deps(temp, settings), sender)
        .await
        .expect("hub")
}

fn webhook() -> ChannelConfig {
    ChannelConfig {
        id: "hook".into(),
        name: "Hook".into(),
        enabled: true,
        kind: ChannelKind::Webhook,
    }
}

async fn save(hub: &AlertsHub) -> Result<(), RemoteError> {
    hub.configure(ConfigureCommand::UpsertChannel(webhook()), None)
        .await?;
    let command = ConfigureCommand::SetChannelSecret {
        channel_id: "hook".into(),
        secret: Secret(HOOK.into()),
    };
    hub.configure(command, None).await
}

async fn send(hub: &AlertsHub) -> Result<(), RemoteError> {
    let command = ConfigureCommand::TestChannel {
        channel_id: "hook".into(),
    };
    hub.configure(command, None).await
}

#[tokio::test]
async fn a_channel_is_saved_and_sent_through_the_proxy_without_local_dns() {
    let temp = TempStore::open().await;
    let settings = Arc::new(MemorySettingsStore::default());
    let recorder = RecordingProxy::refusing();
    let proxy = ProxyRouter::new(&recorder.setting(&[]));
    let hub = strict_hub(&temp, settings, &proxy, Names::unknown()).await;

    save(&hub).await.expect("the proxy can resolve the name");
    let err = send(&hub).await.expect_err("this proxy refuses everything");

    assert!(err.message.contains("proxy"), "{}", err.message);
    assert!(!err.message.contains("secret"), "{}", err.message);
    assert_eq!(recorder.requests(), ["CONNECT hooks.example.com:443"]);
}

#[tokio::test]
async fn a_name_on_the_local_network_is_refused_on_save_with_a_proxy_too() {
    let temp = TempStore::open().await;
    let settings = Arc::new(MemorySettingsStore::default());
    let recorder = RecordingProxy::refusing();
    let proxy = ProxyRouter::new(&recorder.setting(&[]));
    let names = Names::known(&[("hooks.example.com", "10.0.0.5")]);
    let hub = strict_hub(&temp, settings, &proxy, names).await;

    let err = save(&hub).await.expect_err("a private address");

    assert_eq!(err.code, ErrorCode::BadRequest);
    assert!(recorder.requests().is_empty());
}

#[tokio::test]
async fn a_stored_channel_works_once_the_proxy_is_set_without_a_restart() {
    let temp = TempStore::open().await;
    let settings: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
    let recorder = RecordingProxy::refusing();
    let proxy = ProxyRouter::new(&recorder.setting(&[]));
    let first = strict_hub(&temp, settings.clone(), &proxy, Names::unknown()).await;
    save(&first).await.expect("saved");
    drop(first);

    proxy.set(&ProxySetting::Off);
    let hub = strict_hub(&temp, settings, &proxy, Names::unknown()).await;
    let err = send(&hub).await.expect_err("nothing resolves the name");
    assert!(err.message.contains("resolved"), "{}", err.message);
    assert!(recorder.requests().is_empty());

    proxy.set(&recorder.setting(&[]));
    send(&hub).await.expect_err("this proxy refuses everything");
    assert_eq!(recorder.requests(), ["CONNECT hooks.example.com:443"]);
}
