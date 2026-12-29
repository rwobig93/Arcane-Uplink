//! A saved mail password stays with the server and account it was entered for.

use std::sync::atomic::{AtomicBool, Ordering};

use uplink_collectors::error::PersistError;

use super::mail::*;
use super::*;

/// The channel as the form sends it back after an edit: the stored user name
/// is kept by its flag.
fn edited(hub: &AlertsHub, edit: impl FnOnce(&mut ChannelKind)) -> ChannelConfig {
    let mut config = hub.channel_views().remove(0).config;
    edit(&mut config.kind);
    config
}

fn set_host(kind: &mut ChannelKind, value: &str) {
    if let ChannelKind::Smtp { host, .. } = kind {
        *host = value.into();
    }
}

fn set_port(kind: &mut ChannelKind, value: u16) {
    if let ChannelKind::Smtp { port, .. } = kind {
        *port = value;
    }
}

fn password_saved(hub: &AlertsHub) -> bool {
    hub.channel_views()[0].secret_set
}

/// The test message is refused for want of a password, and the server never
/// hears from the agent.
async fn assert_asks_for_the_password(hub: &AlertsHub, server: &FakeMailServer) {
    assert!(!password_saved(hub));
    let err = test_send(hub).await.expect_err("no password to send");
    assert!(err.message.contains("is not saved"), "{}", err.message);
    assert!(
        server.commands.lock().is_empty(),
        "{:?}",
        server.commands.lock()
    );
}

/// A hub with a password saved for `localhost` at `server`, unencrypted as
/// only this computer may be.
async fn saved_for(temp: &TempStore, server: &FakeMailServer) -> Arc<AlertsHub> {
    let stored = mail("localhost", server.address.port(), SmtpTls::None);
    hub_with_stored(temp, stored, &["127.0.0.1"]).await
}

#[tokio::test]
async fn a_changed_host_is_not_sent_the_saved_password() {
    let server = FakeMailServer::start("127.0.0.1").await;
    let temp = TempStore::open().await;
    let hub = saved_for(&temp, &server).await;

    save(&hub, edited(&hub, |kind| set_host(kind, "127.0.0.1")))
        .await
        .expect("saved");
    assert_asks_for_the_password(&hub, &server).await;

    save_password(&hub).await.expect("typed again");
    test_send(&hub).await.expect("sent");
    assert!(server.saw("AUTH PLAIN"), "{:?}", server.commands.lock());
}

#[tokio::test]
async fn a_changed_port_is_not_sent_the_saved_password() {
    let first = FakeMailServer::start("127.0.0.1").await;
    let second = FakeMailServer::start("127.0.0.1").await;
    let temp = TempStore::open().await;
    let hub = saved_for(&temp, &first).await;

    let port = second.address.port();
    save(&hub, edited(&hub, |kind| set_port(kind, port)))
        .await
        .expect("saved");
    assert_asks_for_the_password(&hub, &second).await;
}

#[tokio::test]
async fn another_spelling_of_the_server_and_other_edits_keep_the_password() {
    let server = FakeMailServer::start("127.0.0.1").await;
    let temp = TempStore::open().await;
    let hub = saved_for(&temp, &server).await;

    let mut config = edited(&hub, |kind| {
        set_host(kind, "LocalHost.");
        if let ChannelKind::Smtp { from, to, .. } = kind {
            *from = "other@example.com".into();
            to.push("second@example.com".into());
        }
    });
    config.name = "Renamed".into();
    save(&hub, config).await.expect("saved");

    assert!(password_saved(&hub));
    test_send(&hub).await.expect("sent");
    assert!(server.saw("AUTH PLAIN"), "{:?}", server.commands.lock());
}

#[tokio::test]
async fn another_user_name_is_not_signed_in_with_the_saved_password() {
    for username in [Some("someone else"), None] {
        let server = FakeMailServer::start("127.0.0.1").await;
        let temp = TempStore::open().await;
        let hub = saved_for(&temp, &server).await;
        let config = edited(&hub, |kind| {
            if let ChannelKind::Smtp {
                username: name,
                username_set,
                ..
            } = kind
            {
                *name = username.map(Into::into);
                *username_set = false;
            }
        });
        save(&hub, config).await.expect("saved");
        assert!(!password_saved(&hub), "{username:?}");
    }
}

#[tokio::test]
async fn turning_encryption_off_removes_the_password() {
    let temp = TempStore::open().await;
    let stored = mail("127.0.0.1", 25, SmtpTls::StartTls);
    let hub = hub_with_stored(&temp, stored, &[]).await;

    let to_implicit = edited(&hub, |kind| {
        if let ChannelKind::Smtp { tls, .. } = kind {
            *tls = SmtpTls::Implicit;
        }
    });
    save(&hub, to_implicit).await.expect("saved");
    assert!(password_saved(&hub), "still encrypted");

    let to_none = edited(&hub, |kind| {
        if let ChannelKind::Smtp { tls, .. } = kind {
            *tls = SmtpTls::None;
        }
    });
    save(&hub, to_none).await.expect("saved");
    assert!(!password_saved(&hub));
}

/// A deletion that was interrupted, or a password stored ahead of its channel.
#[tokio::test]
async fn a_new_channel_does_not_take_over_a_password_left_under_its_id() {
    let server = FakeMailServer::start("127.0.0.1").await;
    let temp = TempStore::open().await;
    deps(&temp, Arc::new(MemorySettingsStore::default()))
        .secrets
        .set("mail", PASSWORD)
        .expect("left behind");
    let hub = strict_hub(&temp, Arc::new(MemorySettingsStore::default()), &[]).await;

    let config = mail("127.0.0.1", server.address.port(), SmtpTls::None);
    save(&hub, config).await.expect("saved");
    assert_asks_for_the_password(&hub, &server).await;
}

/// The password would otherwise travel as the other service's access token.
#[tokio::test]
async fn a_mail_channel_changed_to_another_type_loses_the_password() {
    let temp = TempStore::open().await;
    let stored = mail(PUBLIC, 587, SmtpTls::StartTls);
    let hub = hub_with_stored(&temp, stored.clone(), &[]).await;
    let gotify = ChannelConfig {
        kind: ChannelKind::Gotify {
            server_url: "https://8.8.4.4".into(),
            server_url_set: false,
        },
        ..stored
    };
    save(&hub, gotify).await.expect("saved");
    assert!(!password_saved(&hub));
}

/// Settings whose writes can be made to fail.
#[derive(Default)]
struct Settings {
    inner: MemorySettingsStore,
    read_only: AtomicBool,
}

#[async_trait]
impl SettingsStore for Settings {
    async fn load(&self, key: &str) -> Result<Option<Vec<u8>>, PersistError> {
        self.inner.load(key).await
    }

    async fn save(&self, key: &str, value: Vec<u8>) -> Result<(), PersistError> {
        match self.read_only.load(Ordering::SeqCst) {
            true => Err(PersistError("read only".into())),
            false => self.inner.save(key, value).await,
        }
    }
}

#[tokio::test]
async fn the_password_is_removed_before_the_new_server_is_stored() {
    let temp = TempStore::open().await;
    let settings = Arc::new(Settings::default());
    let hub = strict_hub(&temp, settings.clone(), &[]).await;
    save(&hub, mail(PUBLIC, 587, SmtpTls::StartTls))
        .await
        .expect("saved");
    save_password(&hub).await.expect("password stored");

    settings.read_only.store(true, Ordering::SeqCst);
    let elsewhere = edited(&hub, |kind| set_host(kind, "8.8.4.4"));
    save(&hub, elsewhere).await.expect_err("not stored");
    assert!(!password_saved(&hub));
}
