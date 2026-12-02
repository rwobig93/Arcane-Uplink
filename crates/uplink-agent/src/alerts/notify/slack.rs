//! Slack notifier: formats the alert for a Slack incoming webhook and posts
//! it to the configured URL (`ChannelKind::Slack` - "Webhook URL is the
//! secret"). See <https://api.slack.com/messaging/webhooks>.

use async_trait::async_trait;
use serde::Serialize;

use crate::alerts::lifecycle::AlertEvent;
use crate::alerts::notify::sender::HttpSender;
use crate::alerts::notify::{Notifier, NotifierError};
use crate::alerts::wording::Wording;

#[derive(Debug, Serialize)]
struct SlackPayload {
    text: String,
}

pub struct SlackNotifier {
    sender: HttpSender,
    webhook_url: String,
}

impl SlackNotifier {
    pub fn new(sender: HttpSender, webhook_url: impl Into<String>) -> Self {
        Self {
            sender,
            webhook_url: webhook_url.into(),
        }
    }
}

#[async_trait]
impl Notifier for SlackNotifier {
    async fn notify(&self, event: &AlertEvent) -> Result<(), NotifierError> {
        let title = Wording::notification_title(event.severity, &event.rule_name, event.resolved);
        let payload = SlackPayload {
            text: format!("*{title}*\n{}", event.summary),
        };
        self.sender
            .post_json(&self.webhook_url, &payload, &[])
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::notify::test_support::sample_event;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    #[tokio::test]
    async fn posts_a_text_payload_containing_the_summary() {
        let server = MockServer::start().await;
        let event = sample_event();
        let expected_summary = event.summary.clone();
        Mock::given(method("POST"))
            .and(path("/hook"))
            .and(move |req: &Request| {
                let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
                body["text"]
                    .as_str()
                    .is_some_and(|text| text.contains(&expected_summary))
            })
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;

        let notifier =
            SlackNotifier::new(HttpSender::for_tests(), format!("{}/hook", server.uri()));
        notifier.notify(&event).await.expect("notify");
    }

    #[tokio::test]
    async fn the_text_starts_with_the_shared_alert_title() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(|req: &Request| {
                let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
                body["text"]
                    .as_str()
                    .is_some_and(|text| text.starts_with("*[Critical] Endpoint down - alert*\n"))
            })
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;

        let notifier = SlackNotifier::new(HttpSender::for_tests(), server.uri());
        notifier.notify(&sample_event()).await.expect("notify");
    }

    #[tokio::test]
    async fn non_2xx_surfaces_as_notifier_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let notifier = SlackNotifier::new(HttpSender::for_tests(), server.uri());
        let err = notifier.notify(&sample_event()).await.unwrap_err();
        assert!(matches!(
            err,
            NotifierError::RemoteRejected { status: 404, .. }
        ));
    }
}
