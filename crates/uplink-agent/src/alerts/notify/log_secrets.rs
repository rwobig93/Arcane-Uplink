//! Delivery failures must never put channel secrets into the logs, at the
//! default level or the detailed one a user can switch to.

use std::io;
use std::sync::{Arc, Mutex, OnceLock};

use tracing::dispatcher::Dispatch;
use tracing_subscriber::fmt::MakeWriter;
use uplink_core::action::Action;
use uplink_proto::agent::LogLevel;

use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::gotify::GotifyNotifier;
use super::ntfy::NtfyNotifier;
use super::sender::HttpSender;
use super::test_support::sample_event;
use super::webhook::WebhookNotifier;
use super::{ActionDispatcher, ChannelRegistry};
use crate::alerts::test_support::InMemoryPersistence;
use crate::logging::level_filter;

const SECRET: &str = "XXXTOKENXXX";
const TOPIC: &str = "private-topic";

/// Collects everything a subscriber writes.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

struct CapturedWriter(Captured);

impl io::Write for CapturedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (self.0).0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Captured {
    type Writer = CapturedWriter;

    fn make_writer(&'a self) -> Self::Writer {
        CapturedWriter(self.clone())
    }
}

impl Captured {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

/// A callsite first reached on a thread with no subscriber caches "never
/// interested"; a registered dispatcher that outlives the tests keeps
/// callsites enabled so a later capture still sees them.
fn keep_callsites_enabled() {
    static KEEP: OnceLock<Dispatch> = OnceLock::new();
    KEEP.get_or_init(|| {
        Dispatch::new(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::TRACE)
                .with_writer(io::sink)
                .finish(),
        )
    });
}

async fn failing_delivery_logs(level: LogLevel) -> String {
    keep_callsites_enabled();
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(level_filter(level))
        .with_ansi(false)
        .with_writer(captured.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    tracing::warn!("log capture active");

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(403).set_body_string(format!("denied {SECRET}")))
        .mount(&server)
        .await;

    let registry = Arc::new(ChannelRegistry::new());
    registry.insert(
        "ntfy",
        Arc::new(NtfyNotifier::new(
            HttpSender::for_tests(),
            server.uri(),
            TOPIC,
            Some(SECRET.to_string()),
        )),
    );
    registry.insert(
        "gotify",
        Arc::new(GotifyNotifier::new(
            HttpSender::for_tests(),
            server.uri(),
            SECRET,
        )),
    );
    registry.insert(
        "webhook",
        Arc::new(WebhookNotifier::new(
            HttpSender::for_tests(),
            format!("{}/hook/{SECRET}", server.uri()),
        )),
    );
    let dispatcher = ActionDispatcher::new(registry, Arc::new(InMemoryPersistence::default()));
    let actions: Vec<Action> = ["ntfy", "gotify", "webhook"]
        .into_iter()
        .map(|channel_id| Action::Notify {
            channel_id: channel_id.into(),
        })
        .collect();
    dispatcher
        .dispatch(Some("r1"), None, &sample_event(), &actions)
        .await;
    captured.text()
}

#[tokio::test]
async fn failed_deliveries_do_not_log_channel_secrets_at_the_default_level() {
    let logs = failing_delivery_logs(LogLevel::Info).await;
    assert!(logs.contains("log capture active"), "{logs}");
    assert!(!logs.contains(SECRET), "{logs}");
    assert!(!logs.contains(TOPIC), "{logs}");
}

#[tokio::test]
async fn failed_deliveries_do_not_log_channel_secrets_at_the_detailed_level() {
    let logs = failing_delivery_logs(LogLevel::Debug).await;
    assert!(logs.contains("log capture active"), "{logs}");
    assert!(!logs.contains(SECRET), "{logs}");
    assert!(!logs.contains(TOPIC), "{logs}");
}
