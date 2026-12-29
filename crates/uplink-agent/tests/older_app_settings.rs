//! An app that does not know a setting saves the page it is on: the agent
//! keeps the stored value instead of resetting it, and still follows
//! everything the app did say.
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::mpsc;
use uplink_agent::authz::{Authorizer, AuthzDecision};
use uplink_agent::dispatch::{Dispatcher, PillarService, RequestContext};
use uplink_core::tier::PermissionTier;
use uplink_proto::alerts::{self, ChannelConfig, ChannelKind, ChannelView, SmtpTls};
use uplink_proto::codec::FrameCodec;
use uplink_proto::envelope::{Request, Response};
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::events::{self, EntityExclusion, EventKind, EventSettings, ExcludedMode};
use uplink_proto::handshake::{PREVIOUS_PROTOCOL_VERSION, PROTOCOL_VERSION};
use uplink_proto::pillar::{NoTopic, PillarCommand};
use uplink_proto::transport::{PeerCredentials, WindowsPeer};

struct AllowAll;

#[async_trait]
impl Authorizer for AllowAll {
    async fn admit(&self, _peer: &PeerCredentials) -> AuthzDecision {
        AuthzDecision::Allow
    }

    async fn authorize(&self, _peer: &PeerCredentials, _required: PermissionTier) -> AuthzDecision {
        AuthzDecision::Allow
    }
}

/// Keeps what it is sent, like the stores behind the real services.
#[derive(Clone, Default)]
struct Events {
    stored: Arc<Mutex<EventSettings>>,
    unreadable: bool,
}

#[async_trait]
impl PillarService for Events {
    type Command = events::Command;
    type Topic = NoTopic;

    async fn handle(
        &self,
        command: events::Command,
        _ctx: &RequestContext,
    ) -> Result<events::Response, RemoteError> {
        match command {
            events::Command::Read(events::ReadCommand::Settings) if self.unreadable => {
                Err(RemoteError::new(ErrorCode::Internal, "Disk error."))
            }
            events::Command::Read(events::ReadCommand::Settings) => Ok(events::Response::Settings(
                self.stored.lock().unwrap().clone(),
            )),
            events::Command::Configure(events::ConfigureCommand::SetSettings(settings)) => {
                *self.stored.lock().unwrap() = settings;
                Ok(events::Response::Ack)
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    async fn subscribe(
        &self,
        topic: NoTopic,
        _ctx: &RequestContext,
    ) -> Result<mpsc::Receiver<NoTopic>, RemoteError> {
        match topic {}
    }
}

#[derive(Clone, Default)]
struct Channels(Arc<Mutex<Vec<ChannelConfig>>>);

#[async_trait]
impl PillarService for Channels {
    type Command = alerts::Command;
    type Topic = NoTopic;

    async fn handle(
        &self,
        command: alerts::Command,
        _ctx: &RequestContext,
    ) -> Result<alerts::Response, RemoteError> {
        let mut stored = self.0.lock().unwrap();
        match command {
            alerts::Command::Read(alerts::ReadCommand::Channels) => Ok(alerts::Response::Channels(
                stored
                    .iter()
                    .map(|config| ChannelView {
                        config: config.clone(),
                        secret_set: true,
                        problem: None,
                    })
                    .collect(),
            )),
            alerts::Command::Configure(alerts::ConfigureCommand::UpsertChannel(channel)) => {
                stored.retain(|kept| kept.id != channel.id);
                stored.push(channel);
                Ok(alerts::Response::Ack)
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    async fn subscribe(
        &self,
        topic: NoTopic,
        _ctx: &RequestContext,
    ) -> Result<mpsc::Receiver<NoTopic>, RemoteError> {
        match topic {}
    }
}

fn ctx(protocol_version: u16) -> RequestContext {
    RequestContext {
        peer: PeerCredentials::Windows(WindowsPeer {
            pid: 1,
            user_sid: "S-1-5-21-1".into(),
            is_local_system: false,
            is_elevated_admin: true,
            is_interactive: true,
        }),
        protocol_version,
    }
}

fn strip(value: &mut Value, fields: &[&str]) {
    match value {
        Value::Object(map) => {
            map.retain(|name, _| !fields.contains(&name.as_str()));
            map.values_mut().for_each(|value| strip(value, fields));
        }
        Value::Array(items) => items.iter_mut().for_each(|value| strip(value, fields)),
        _ => {}
    }
}

/// The request as an app sends it that has never heard of `fields`.
fn from_older_app<C: PillarCommand>(command: &C, fields: &[&str]) -> Request {
    let mut body: Value = FrameCodec::decode(&FrameCodec::encode(command).unwrap()).unwrap();
    strip(&mut body, fields);
    Request {
        tier: command.tier(),
        pillar: C::PILLAR.into(),
        body: FrameCodec::encode(&body).unwrap(),
        defaulted: None,
    }
}

async fn save(service: impl PillarService, version: u16, request: &Request) -> Response {
    let mut dispatcher = Dispatcher::new(Arc::new(AllowAll));
    dispatcher.register(service).unwrap();
    dispatcher.handle_request(request, &ctx(version)).await
}

fn mail(host: &str, allow_private_networks: bool) -> ChannelConfig {
    ChannelConfig {
        id: "mail".into(),
        name: "Mail".into(),
        enabled: true,
        kind: ChannelKind::Smtp {
            host: host.into(),
            port: 587,
            tls: SmtpTls::StartTls,
            username: None,
            username_set: false,
            from: "a@example.com".into(),
            to: vec!["b@example.com".into()],
            allow_private_networks,
        },
    }
}

fn upsert(channel: ChannelConfig) -> alerts::Command {
    alerts::Command::Configure(alerts::ConfigureCommand::UpsertChannel(channel))
}

fn set(settings: &EventSettings) -> events::Command {
    events::Command::Configure(events::ConfigureCommand::SetSettings(settings.clone()))
}

#[tokio::test]
async fn an_app_that_does_not_know_a_channel_option_keeps_it() {
    let channels = Channels::default();
    channels.0.lock().unwrap().push(mail("mail.lan", true));
    let request = from_older_app(
        &upsert(mail("relay.lan", false)),
        &["allow_private_networks"],
    );

    let reply = save(channels.clone(), PROTOCOL_VERSION, &request).await;

    assert!(matches!(reply, Response::Ok { .. }), "{reply:?}");
    assert_eq!(*channels.0.lock().unwrap(), [mail("relay.lan", true)]);
}

#[tokio::test]
async fn the_previous_release_line_keeps_the_exclusion_mode_and_patterns() {
    let kind = EventKind::NetworkFirstSeen;
    let entry = |key: &str, pattern: Option<&str>| EntityExclusion {
        key: key.into(),
        label: key.into(),
        detail: None,
        pattern: pattern.map(Into::into),
    };
    let stored = EventSettings {
        excluded_mode: ExcludedMode::Ignore,
        ..EventSettings::default()
    }
    .with_exclusion(&kind, entry("kept", Some("^kept")))
    .with_exclusion(&kind, entry("removed", None));
    let service = Events {
        stored: Arc::new(Mutex::new(stored.clone())),
        ..Events::default()
    };
    let saved = stored.without_exclusion(&kind, "removed");
    let request = from_older_app(&set(&saved), &["excluded_mode", "pattern"]);

    let reply = save(service.clone(), PREVIOUS_PROTOCOL_VERSION, &request).await;

    assert!(matches!(reply, Response::Ok { .. }), "{reply:?}");
    assert_eq!(*service.stored.lock().unwrap(), saved);
}

/// An app that knows the option and switches it off is not overruled.
#[tokio::test]
async fn an_app_of_this_release_can_reset_an_option() {
    let channels = Channels::default();
    channels.0.lock().unwrap().push(mail("mail.lan", true));
    let request = Request::from_command(&upsert(mail("mail.lan", false))).unwrap();

    let reply = save(channels.clone(), PROTOCOL_VERSION, &request).await;

    assert!(matches!(reply, Response::Ok { .. }), "{reply:?}");
    assert_eq!(*channels.0.lock().unwrap(), [mail("mail.lan", false)]);
}

/// Saving without knowing what would be lost is refused.
#[tokio::test]
async fn an_incomplete_save_is_refused_while_the_stored_settings_cannot_be_read() {
    let stored = EventSettings {
        excluded_mode: ExcludedMode::Ignore,
        ..EventSettings::default()
    };
    let service = Events {
        stored: Arc::new(Mutex::new(stored.clone())),
        unreadable: true,
    };
    let request = from_older_app(&set(&stored), &["excluded_mode"]);

    let reply = save(service.clone(), PREVIOUS_PROTOCOL_VERSION, &request).await;

    assert!(
        matches!(&reply, Response::Error(error) if error.code == ErrorCode::Internal),
        "{reply:?}"
    );
    assert_eq!(*service.stored.lock().unwrap(), stored);
}
