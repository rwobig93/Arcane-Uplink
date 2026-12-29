//! Channel ids that could reach the agent's own secrets.

use super::*;
use crate::alerts::channel_cipher::DATA_KEY_ENTRY;
use crate::alerts::secrets::SecretStoreError;
use crate::runtime::local_api::TOKEN_KEY;
use crate::runtime::proxy::LOGIN_KEY;

const API_TOKEN: &str = "XXAPITOKENXX";
const SERVICE: &str = "arcane-uplink-alerts";

/// Secrets matched the way Windows Credential Manager matches names, with a
/// log of the ids read.
#[derive(Default)]
struct WindowsLikeSecrets {
    entries: parking_lot::Mutex<BTreeMap<String, String>>,
    reads: parking_lot::Mutex<Vec<String>>,
}

impl WindowsLikeSecrets {
    fn target(id: &str) -> String {
        let name = format!("{id}.{SERVICE}").to_ascii_lowercase();
        let name = name.split('\0').next().unwrap_or_default();
        name.strip_prefix("legacygeneric:target=")
            .unwrap_or(name)
            .to_owned()
    }

    fn reads_of(&self, id: &str) -> usize {
        self.reads.lock().iter().filter(|read| *read == id).count()
    }
}

impl SecretStore for WindowsLikeSecrets {
    fn set(&self, id: &str, value: &str) -> Result<(), SecretStoreError> {
        self.entries.lock().insert(Self::target(id), value.into());
        Ok(())
    }

    fn get(&self, id: &str) -> Result<Option<String>, SecretStoreError> {
        self.reads.lock().push(id.into());
        Ok(self.entries.lock().get(&Self::target(id)).cloned())
    }

    fn delete(&self, id: &str) -> Result<(), SecretStoreError> {
        self.entries.lock().remove(&Self::target(id));
        Ok(())
    }
}

/// An agent whose secret store holds the local API token and a data key.
struct Agent {
    temp: TempStore,
    settings: Arc<dyn SettingsStore>,
    secrets: Arc<WindowsLikeSecrets>,
    server: MockServer,
}

impl Agent {
    async fn new() -> Self {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let agent = Self {
            temp: TempStore::open().await,
            settings: Arc::new(MemorySettingsStore::default()),
            secrets: Arc::default(),
            server,
        };
        agent.secrets.set(TOKEN_KEY, API_TOKEN).unwrap();
        // Creates the data key.
        ChannelFieldCipher::load(agent.secrets.clone())
            .seal_all(&[agent.gotify("any")], &[])
            .unwrap();
        agent
    }

    async fn hub(&self) -> Arc<AlertsHub> {
        let deps = AlertsHubDeps {
            secrets: self.secrets.clone(),
            ..deps(&self.temp, self.settings.clone())
        };
        AlertsHub::load_with_sender(deps, HttpSender::for_tests())
            .await
            .unwrap()
    }

    /// A channel that sends its secret to the mock server as a header.
    fn gotify(&self, id: &str) -> ChannelConfig {
        ChannelConfig {
            id: id.into(),
            name: "Gotify".into(),
            enabled: true,
            kind: ChannelKind::Gotify {
                server_url: self.server.uri(),
                server_url_set: false,
            },
        }
    }

    async fn store(&self, channels: Vec<ChannelConfig>) {
        self.settings
            .save_typed(&AlertsHub::key(CHANNELS), &channels)
            .await
            .unwrap();
    }

    async fn stored_ids(&self) -> Vec<String> {
        let stored: Vec<ChannelConfig> = self
            .settings
            .load_or_default(&AlertsHub::key(CHANNELS))
            .await
            .unwrap();
        stored.into_iter().map(|config| config.id).collect()
    }

    fn secrets_now(&self) -> BTreeMap<String, String> {
        self.secrets.entries.lock().clone()
    }

    async fn requests(&self) -> usize {
        self.server.received_requests().await.unwrap().len()
    }
}

/// Each internal entry in every spelling that reaches it, plus the prefix kept
/// for later ones.
fn reserved_ids() -> Vec<String> {
    let mut ids: Vec<String> = [DATA_KEY_ENTRY, TOKEN_KEY, LOGIN_KEY]
        .into_iter()
        .flat_map(|entry| {
            [
                entry.to_string(),
                entry.to_uppercase(),
                format!(" {entry} "),
                format!("{entry}.{SERVICE}\0"),
                format!("LegacyGeneric:target={entry}"),
            ]
        })
        .collect();
    ids.push("arcane-uplink.later".into());
    ids
}

async fn refused(hub: &AlertsHub, command: ConfigureCommand, id: &str) {
    let result = hub.configure(command, None).await;
    let Err(err) = result else {
        panic!("{id:?} was accepted");
    };
    assert_eq!(
        (err.code, err.message.as_str()),
        (
            ErrorCode::BadRequest,
            "That channel name is reserved. Choose another."
        ),
        "{id:?}"
    );
}

#[tokio::test]
async fn saving_a_channel_with_a_reserved_id_is_refused() {
    let agent = Agent::new().await;
    let hub = agent.hub().await;
    for id in reserved_ids() {
        let command = ConfigureCommand::UpsertChannel(agent.gotify(&id));
        refused(&hub, command, &id).await;
    }
    assert!(agent.stored_ids().await.is_empty());
    assert!(hub.channel_views().is_empty());
}

#[tokio::test]
async fn setting_a_secret_under_a_reserved_id_is_refused() {
    let agent = Agent::new().await;
    let hub = agent.hub().await;
    let before = agent.secrets_now();
    for channel_id in reserved_ids() {
        let command = ConfigureCommand::SetChannelSecret {
            channel_id: channel_id.clone(),
            secret: Secret("replaced".into()),
        };
        refused(&hub, command, &channel_id).await;
        assert_eq!(agent.secrets_now(), before, "{channel_id:?}");
    }
}

#[tokio::test]
async fn deleting_a_reserved_id_that_is_no_channel_is_refused() {
    let agent = Agent::new().await;
    let hub = agent.hub().await;
    let before = agent.secrets_now();
    for channel_id in reserved_ids() {
        let command = ConfigureCommand::DeleteChannel {
            channel_id: channel_id.clone(),
        };
        refused(&hub, command, &channel_id).await;
        assert_eq!(agent.secrets_now(), before, "{channel_id:?}");
    }
}

/// The channel is already stored, so only the id can stop the send.
#[tokio::test]
async fn testing_a_stored_channel_with_a_reserved_id_sends_nothing() {
    for channel_id in reserved_ids() {
        let agent = Agent::new().await;
        agent.store(vec![agent.gotify(&channel_id)]).await;
        let hub = agent.hub().await;
        let command = ConfigureCommand::TestChannel {
            channel_id: channel_id.clone(),
        };
        refused(&hub, command, &channel_id).await;
        assert_eq!(agent.requests().await, 0, "{channel_id:?}");
    }
}

/// Such a channel is listed and reported but never built, its secret is never
/// read, and deleting it leaves the agent's secret in place.
#[tokio::test]
async fn a_stored_channel_with_a_reserved_id_is_skipped_reported_and_removable() {
    for id in reserved_ids() {
        let agent = Agent::new().await;
        agent.secrets.set("push", "app-token").unwrap();
        agent
            .store(vec![agent.gotify(&id), agent.gotify("push")])
            .await;
        let before = agent.secrets_now();
        agent.secrets.reads.lock().clear();

        let hub = agent.hub().await;
        assert!(!hub.channels.contains(&id), "{id:?} was loaded");
        let views = hub.channel_views();
        let view = views.iter().find(|view| view.config.id == id).unwrap();
        assert!(!view.secret_set, "{id:?}");
        let key_loads = usize::from(id == DATA_KEY_ENTRY);
        assert_eq!(agent.secrets.reads_of(&id), key_loads, "{id:?} was read");
        let faults = hub.channel_faults();
        assert_eq!(faults.len(), 1, "{faults:?}");
        assert!(faults[0].contains("reserved for the agent"), "{faults:?}");

        send_test(&hub, "push").await;
        let sent = agent.server.received_requests().await.unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].headers.get(TOKEN_HEADER).unwrap(), "app-token");

        assert_eq!(upsert(&hub, agent.gotify("other")).await, Ok(()));
        assert!(agent.stored_ids().await.contains(&id), "kept until deleted");

        hub.configure(
            ConfigureCommand::DeleteChannel {
                channel_id: id.clone(),
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(agent.secrets_now(), before, "{id:?}");
        assert_eq!(agent.stored_ids().await, ["push", "other"]);
        assert!(hub.channel_faults().is_empty());
    }
}

/// A leftover channel with a reserved id must not stop the first channel that
/// needs encryption from being saved, now or when an older list is loaded.
#[tokio::test]
async fn a_reserved_id_does_not_hold_up_the_data_key() {
    for legacy in [vec![], vec!["push"]] {
        let agent = Agent::new().await;
        agent.secrets.delete(DATA_KEY_ENTRY).unwrap();
        let mut channels = vec![agent.gotify(TOKEN_KEY)];
        channels.extend(legacy.iter().map(|id| agent.gotify(id)));
        agent.store(channels).await;

        let hub = agent.hub().await;
        assert_eq!(hub.channel_faults().len(), 1, "{:?}", hub.channel_faults());
        assert_eq!(upsert(&hub, agent.gotify("push")).await, Ok(()));
        assert!(agent.secrets.get(DATA_KEY_ENTRY).unwrap().is_some());
    }
}

#[tokio::test]
async fn an_ordinary_channel_is_saved_tested_and_deleted_with_its_secret() {
    let agent = Agent::new().await;
    let hub = agent.hub().await;
    let before = agent.secrets_now();
    let channel_id = "channel-19b6a3f2c10-4d2c-0".to_string();
    assert_eq!(upsert(&hub, agent.gotify(&channel_id)).await, Ok(()));
    hub.configure(
        ConfigureCommand::SetChannelSecret {
            channel_id: channel_id.clone(),
            secret: Secret("app-token".into()),
        },
        None,
    )
    .await
    .unwrap();
    send_test(&hub, &channel_id).await;
    assert_eq!(agent.requests().await, 1);
    hub.configure(ConfigureCommand::DeleteChannel { channel_id }, None)
        .await
        .unwrap();
    assert_eq!(agent.secrets_now(), before);
    assert!(agent.stored_ids().await.is_empty());
}
