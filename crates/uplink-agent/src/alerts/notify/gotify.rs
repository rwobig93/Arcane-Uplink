//! Gotify notifier: POSTs to a configured Gotify server's message API with
//! the configured application token (`ChannelKind::Gotify` - "Application
//! token is the secret"). See <https://gotify.net/docs/pushmsg>.
//!
//! The token goes in the `X-Gotify-Key` header, never in the query string:
//! a URL-borne token ends up in transport error messages, proxy logs and the
//! `actions_log` audit row (review finding F1).

use async_trait::async_trait;
use serde::Serialize;

use crate::alerts::lifecycle::AlertEvent;
use crate::alerts::notify::sender::HttpSender;
use crate::alerts::notify::{Notifier, NotifierError};

/// Gotify's per-application token header.
pub const TOKEN_HEADER: &str = "X-Gotify-Key";

/// Gotify priority only affects the Android app's intrusiveness (0-10);
/// mapped coarsely from `Severity`.
fn priority(severity: uplink_proto::alerts::Severity) -> u8 {
    use uplink_proto::alerts::Severity;
    match severity {
        Severity::Critical => 8,
        Severity::Warning => 5,
        Severity::Info => 2,
    }
}

#[derive(Debug, Serialize)]
struct GotifyPayload {
    title: String,
    message: String,
    priority: u8,
}

pub struct GotifyNotifier {
    sender: HttpSender,
    server_url: String,
    app_token: String,
}

impl GotifyNotifier {
    pub fn new(
        sender: HttpSender,
        server_url: impl Into<String>,
        app_token: impl Into<String>,
    ) -> Self {
        Self {
            sender,
            server_url: server_url.into(),
            app_token: app_token.into(),
        }
    }

    /// The message endpoint for `server_url`, used both to send and to
    /// validate the destination when the channel is saved.
    pub fn endpoint(server_url: &str) -> String {
        format!("{}/message", server_url.trim_end_matches('/'))
    }
}

#[async_trait]
impl Notifier for GotifyNotifier {
    async fn notify(&self, event: &AlertEvent) -> Result<(), NotifierError> {
        let payload = GotifyPayload {
            title: event.rule_name.clone(),
            message: event.summary.clone(),
            priority: priority(event.severity),
        };
        self.sender
            .post_json(
                &Self::endpoint(&self.server_url),
                &payload,
                &[(TOKEN_HEADER, self.app_token.clone())],
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::notify::test_support::sample_event;
    use wiremock::matchers::{header, method, path, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn posts_to_message_with_the_token_in_the_header_not_the_query_string() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/message"))
            .and(header(TOKEN_HEADER, "app-token"))
            .and(query_param_is_missing("token"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;

        let notifier = GotifyNotifier::new(HttpSender::for_tests(), server.uri(), "app-token");
        notifier.notify(&sample_event()).await.expect("notify");
    }

    #[tokio::test]
    async fn non_2xx_surfaces_as_notifier_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let notifier = GotifyNotifier::new(HttpSender::for_tests(), server.uri(), "bad-token");
        let err = notifier.notify(&sample_event()).await.unwrap_err();
        assert!(matches!(
            err,
            NotifierError::RemoteRejected { status: 401, .. }
        ));
    }

    /// F1: the application token is the channel secret.
    #[tokio::test]
    async fn no_failure_message_contains_the_application_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(401).set_body_string("invalid token XXXTOKENXXX"))
            .mount(&server)
            .await;

        let rejected = GotifyNotifier::new(HttpSender::for_tests(), server.uri(), "XXXTOKENXXX")
            .notify(&sample_event())
            .await
            .unwrap_err()
            .to_string();
        let unreachable =
            GotifyNotifier::new(HttpSender::for_tests(), "http://127.0.0.1:1", "XXXTOKENXXX")
                .notify(&sample_event())
                .await
                .unwrap_err()
                .to_string();

        for message in [rejected, unreachable] {
            assert!(!message.contains("XXXTOKENXXX"), "{message}");
            assert!(!message.contains("127.0.0.1"), "{message}");
        }
    }
}
