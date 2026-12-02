//! ntfy notifier: POSTs to a configured ntfy topic/server per ntfy's publish
//! API (plain-text body, `Title`/`Priority` headers, optional bearer token -
//! `ChannelKind::Ntfy` - "Access token (optional) is the secret"). See
//! <https://docs.ntfy.sh/publish/>.

use async_trait::async_trait;

use crate::alerts::lifecycle::AlertEvent;
use crate::alerts::notify::sender::HttpSender;
use crate::alerts::notify::{Notifier, NotifierError};
use crate::alerts::wording::Wording;

/// ntfy priorities are `1` (min) to `5` (max); `Severity::Critical` maps to
/// `5` (urgent) so it bypasses the recipient's default notification
/// grouping, `Warning` to `4` (high), `Info` to `3` (default).
fn priority(severity: uplink_proto::alerts::Severity) -> &'static str {
    use uplink_proto::alerts::Severity;
    match severity {
        Severity::Critical => "5",
        Severity::Warning => "4",
        Severity::Info => "3",
    }
}

pub struct NtfyNotifier {
    sender: HttpSender,
    server_url: String,
    topic: String,
    access_token: Option<String>,
}

impl NtfyNotifier {
    pub fn new(
        sender: HttpSender,
        server_url: impl Into<String>,
        topic: impl Into<String>,
        access_token: Option<String>,
    ) -> Self {
        Self {
            sender,
            server_url: server_url.into(),
            topic: topic.into(),
            access_token,
        }
    }

    /// The publish endpoint, used both to send and to validate the
    /// destination when the channel is saved.
    pub fn endpoint(server_url: &str, topic: &str) -> String {
        format!("{}/{}", server_url.trim_end_matches('/'), topic)
    }
}

#[async_trait]
impl Notifier for NtfyNotifier {
    async fn notify(&self, event: &AlertEvent) -> Result<(), NotifierError> {
        let title = Wording::notification_title(event.severity, &event.rule_name, event.resolved);
        let mut headers = vec![
            ("Title", title),
            ("Priority", priority(event.severity).to_string()),
        ];
        if let Some(token) = &self.access_token {
            headers.push(("Authorization", format!("Bearer {token}")));
        }
        self.sender
            .post_text(
                &Self::endpoint(&self.server_url, &self.topic),
                event.summary.clone(),
                &headers,
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::notify::test_support::sample_event;
    use wiremock::matchers::{body_string, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn posts_the_summary_as_the_body_with_title_and_priority_headers() {
        let server = MockServer::start().await;
        let event = sample_event();
        Mock::given(method("POST"))
            .and(path("/my-topic"))
            .and(header("Priority", "5"))
            .and(body_string(event.summary.clone()))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;

        let notifier = NtfyNotifier::new(HttpSender::for_tests(), server.uri(), "my-topic", None);
        notifier.notify(&event).await.expect("notify");
    }

    #[tokio::test]
    async fn the_title_uses_the_shared_alert_shape() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header("Title", "[Critical] Endpoint down - alert"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;

        let notifier = NtfyNotifier::new(HttpSender::for_tests(), server.uri(), "topic", None);
        notifier.notify(&sample_event()).await.expect("notify");
    }

    #[tokio::test]
    async fn includes_bearer_auth_when_an_access_token_is_configured() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header("Authorization", "Bearer tok123"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;

        let notifier = NtfyNotifier::new(
            HttpSender::for_tests(),
            server.uri(),
            "topic",
            Some("tok123".to_string()),
        );
        notifier.notify(&sample_event()).await.expect("notify");
    }

    #[tokio::test]
    async fn non_2xx_surfaces_as_notifier_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        let notifier = NtfyNotifier::new(HttpSender::for_tests(), server.uri(), "topic", None);
        let err = notifier.notify(&sample_event()).await.unwrap_err();
        assert!(matches!(
            err,
            NotifierError::RemoteRejected { status: 403, .. }
        ));
    }

    /// F1: the access token is the channel secret.
    #[tokio::test]
    async fn no_failure_message_contains_the_access_token_or_server() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(403).set_body_string("denied XXXTOKENXXX"))
            .mount(&server)
            .await;
        let token = Some("XXXTOKENXXX".to_string());

        let rejected = NtfyNotifier::new(
            HttpSender::for_tests(),
            server.uri(),
            "private-topic",
            token.clone(),
        )
        .notify(&sample_event())
        .await
        .unwrap_err()
        .to_string();
        let unreachable = NtfyNotifier::new(
            HttpSender::for_tests(),
            "http://127.0.0.1:1",
            "private-topic",
            token,
        )
        .notify(&sample_event())
        .await
        .unwrap_err()
        .to_string();

        for message in [rejected, unreachable] {
            assert!(!message.contains("XXXTOKENXXX"), "{message}");
            assert!(!message.contains("private-topic"), "{message}");
            assert!(!message.contains("127.0.0.1"), "{message}");
        }
    }
}
