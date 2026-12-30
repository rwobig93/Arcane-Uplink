//! A saved ntfy or Gotify access token stays with the server it was entered
//! for.

use uplink_core::net_guard::{GuardPolicy, NetGuard};

use super::mail::{save, test_send};
use super::*;
use crate::test_proxy::Names;

const TOKEN: &str = "tok123";
const SAVED: &str = "https://push.example.com";

fn ntfy(server_url: &str) -> ChannelKind {
    ChannelKind::Ntfy {
        server_url: server_url.into(),
        server_url_set: false,
        topic: "alerts".into(),
        topic_set: false,
    }
}

fn gotify(server_url: &str) -> ChannelKind {
    ChannelKind::Gotify {
        server_url: server_url.into(),
        server_url_set: false,
    }
}

fn channel(kind: ChannelKind) -> ChannelConfig {
    ChannelConfig {
        id: "mail".into(),
        name: "Push".into(),
        enabled: true,
        kind,
    }
}

/// A hub with `kind` and its token stored. Plain HTTP and this computer are
/// allowed, and no name is looked up outside the test.
async fn saved_for(temp: &TempStore, kind: ChannelKind) -> Arc<AlertsHub> {
    let settings: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
    settings
        .save_typed(&AlertsHub::key(CHANNELS), &vec![channel(kind)])
        .await
        .expect("stored");
    deps(temp, settings.clone())
        .secrets
        .set("mail", TOKEN)
        .expect("token stored");
    let names = Names::known(&[
        ("push.example.com", "8.8.8.8"),
        ("push.example.com.", "8.8.8.8"),
        ("other.example.com", "8.8.4.4"),
    ]);
    let policy = GuardPolicy::strict()
        .with_plaintext_http()
        .with_private_networks();
    let sender =
        HttpSender::with_guard(NetGuard::new(policy).with_resolver(names)).expect("sender");
    AlertsHub::load_with_sender(deps(temp, settings), sender)
        .await
        .expect("hub")
}

fn token_saved(hub: &AlertsHub) -> bool {
    hub.channel_views()[0].secret_set
}

#[tokio::test]
async fn a_changed_scheme_host_or_port_removes_the_token() {
    for kind in [ntfy, gotify] {
        for server_url in [
            "https://other.example.com",
            "https://push.example.com:8443",
            "http://push.example.com:443",
            "http://push.example.com",
        ] {
            let temp = TempStore::open().await;
            let hub = saved_for(&temp, kind(SAVED)).await;
            save(&hub, channel(kind(server_url))).await.expect("saved");
            assert!(!token_saved(&hub), "{:?}", kind(server_url));
        }
    }
}

#[tokio::test]
async fn the_same_server_keeps_the_token() {
    for kind in [ntfy, gotify] {
        let temp = TempStore::open().await;
        let hub = saved_for(&temp, kind(SAVED)).await;

        // As the form sends an untouched channel back.
        let mut untouched = hub.channel_views().remove(0).config;
        untouched.name = "Renamed".into();
        save(&hub, untouched).await.expect("saved");
        assert!(token_saved(&hub));

        for server_url in [
            "https://Push.Example.com./relay/",
            "https://push.example.com:443",
        ] {
            save(&hub, channel(kind(server_url))).await.expect("saved");
            assert!(token_saved(&hub), "{:?}", kind(server_url));
        }
    }
}

#[tokio::test]
async fn a_changed_topic_keeps_the_token() {
    let temp = TempStore::open().await;
    let hub = saved_for(&temp, ntfy(SAVED)).await;
    let mut config = hub.channel_views().remove(0).config;
    if let ChannelKind::Ntfy {
        topic, topic_set, ..
    } = &mut config.kind
    {
        *topic = "other".into();
        *topic_set = false;
    }
    save(&hub, config).await.expect("saved");
    assert!(token_saved(&hub));
}

/// The token would otherwise reach whatever the other type sends to.
#[tokio::test]
async fn a_token_does_not_follow_a_change_of_channel_type() {
    for (from, to) in [
        (ntfy(SAVED), gotify(SAVED)),
        (gotify(SAVED), ntfy(SAVED)),
        (ChannelKind::Webhook, ntfy(SAVED)),
    ] {
        let temp = TempStore::open().await;
        let hub = saved_for(&temp, from.clone()).await;
        save(&hub, channel(to)).await.expect("saved");
        assert!(!token_saved(&hub), "{from:?}");
    }
}

#[tokio::test]
async fn a_test_message_to_the_new_server_carries_no_saved_token() {
    let (first, second) = (MockServer::start().await, MockServer::start().await);
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&second)
        .await;
    for kind in [ntfy, gotify] {
        let temp = TempStore::open().await;
        let hub = saved_for(&temp, kind(&first.uri())).await;
        save(&hub, channel(kind(&second.uri())))
            .await
            .expect("saved");
        // ntfy sends without a token; Gotify cannot send at all.
        let _ = test_send(&hub).await;
    }
    let requests = second.received_requests().await.expect("recorded");
    assert_eq!(requests.len(), 1);
    for request in requests {
        assert!(!format!("{:?}", request.headers).contains(TOKEN));
    }
}
