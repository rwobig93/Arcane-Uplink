//! Generic webhook notifier: POSTs a JSON payload (alert id, rule, severity,
//! message, fired/resolved, timestamp) to a configured URL. The URL itself
//! is the secret (`ChannelKind::Webhook` - "URL is the secret"), which is why
//! it never appears in an error message - see [`NotifierError::http`].

use async_trait::async_trait;
use serde::Serialize;

use crate::alerts::lifecycle::AlertEvent;
use crate::alerts::notify::sender::HttpSender;
use crate::alerts::notify::{severity_label, Notifier, NotifierError};

#[derive(Debug, Clone, Serialize)]
pub struct WebhookPayload<'a> {
    pub alert_id: i64,
    pub rule_id: &'a str,
    pub rule_name: &'a str,
    pub severity: &'static str,
    pub message: &'a str,
    pub resolved: bool,
    pub ts_unix_ms: i64,
}

impl<'a> WebhookPayload<'a> {
    pub fn from_event(event: &'a AlertEvent) -> Self {
        Self {
            alert_id: event.alert_id,
            rule_id: &event.rule_id,
            rule_name: &event.rule_name,
            severity: severity_label(event.severity),
            message: &event.summary,
            resolved: event.resolved,
            ts_unix_ms: event.ts_unix_ms,
        }
    }
}

pub struct WebhookNotifier {
    sender: HttpSender,
    url: String,
}

impl WebhookNotifier {
    pub fn new(sender: HttpSender, url: impl Into<String>) -> Self {
        Self {
            sender,
            url: url.into(),
        }
    }
}

#[async_trait]
impl Notifier for WebhookNotifier {
    async fn notify(&self, event: &AlertEvent) -> Result<(), NotifierError> {
        self.sender
            .post_json(&self.url, &WebhookPayload::from_event(event), &[])
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::notify::test_support::sample_event;
    use wiremock::matchers::{body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn posts_the_expected_json_payload_to_the_configured_url() {
        let server = MockServer::start().await;
        let event = sample_event();
        let expected = WebhookPayload::from_event(&event);
        Mock::given(method("POST"))
            .and(path("/hook"))
            .and(body_json(&expected))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;

        let notifier =
            WebhookNotifier::new(HttpSender::for_tests(), format!("{}/hook", server.uri()));
        notifier.notify(&event).await.expect("notify");
    }

    #[tokio::test]
    async fn a_non_2xx_response_surfaces_as_a_notifier_error_not_a_panic() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
            .mount(&server)
            .await;

        let notifier = WebhookNotifier::new(HttpSender::for_tests(), server.uri());
        let err = notifier.notify(&sample_event()).await.unwrap_err();
        assert!(matches!(
            err,
            NotifierError::RemoteRejected { status: 500, .. }
        ));
    }

    /// F1: the webhook URL is the channel secret, so no failure message may
    /// carry it - not the unreachable-host case, not the rejected case.
    #[tokio::test]
    async fn no_failure_message_contains_the_webhook_url() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
            .mount(&server)
            .await;
        let secret_path = "/services/T000/B000/XXXXSECRETXXXX";

        let rejected = WebhookNotifier::new(
            HttpSender::for_tests(),
            format!("{}{secret_path}", server.uri()),
        )
        .notify(&sample_event())
        .await
        .unwrap_err()
        .to_string();
        // A port that nothing is listening on: the transport error path.
        let unreachable = WebhookNotifier::new(
            HttpSender::for_tests(),
            format!("http://127.0.0.1:1{secret_path}"),
        )
        .notify(&sample_event())
        .await
        .unwrap_err()
        .to_string();

        for message in [rejected, unreachable] {
            assert!(!message.contains("XXXXSECRETXXXX"), "{message}");
            assert!(!message.contains(secret_path), "{message}");
            assert!(!message.contains("127.0.0.1"), "{message}");
            assert!(!message.contains("boom"), "{message}");
        }
    }
}
