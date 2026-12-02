//! Discord notifier: formats the alert as a Discord webhook embed and posts
//! it to the configured webhook URL (`ChannelKind::Discord` - "Webhook URL
//! is the secret"). See
//! <https://discord.com/developers/docs/resources/webhook#execute-webhook>.

use async_trait::async_trait;
use serde::Serialize;

use crate::alerts::lifecycle::AlertEvent;
use crate::alerts::notify::sender::HttpSender;
use crate::alerts::notify::{Notifier, NotifierError};
use crate::alerts::wording::Wording;

/// Red/orange/blue, roughly matching `Severity::{Critical,Warning,Info}`.
fn embed_colour(severity: uplink_proto::alerts::Severity) -> u32 {
    use uplink_proto::alerts::Severity;
    match severity {
        Severity::Critical => 0x00E0_2424,
        Severity::Warning => 0x00E0_A324,
        Severity::Info => 0x0024_83E0,
    }
}

#[derive(Debug, Serialize)]
struct Embed {
    title: String,
    description: String,
    color: u32,
}

#[derive(Debug, Serialize)]
struct DiscordPayload {
    embeds: Vec<Embed>,
}

pub struct DiscordNotifier {
    sender: HttpSender,
    webhook_url: String,
}

impl DiscordNotifier {
    pub fn new(sender: HttpSender, webhook_url: impl Into<String>) -> Self {
        Self {
            sender,
            webhook_url: webhook_url.into(),
        }
    }
}

#[async_trait]
impl Notifier for DiscordNotifier {
    async fn notify(&self, event: &AlertEvent) -> Result<(), NotifierError> {
        let title = Wording::notification_title(event.severity, &event.rule_name, event.resolved);
        let payload = DiscordPayload {
            embeds: vec![Embed {
                title,
                description: event.summary.clone(),
                color: embed_colour(event.severity),
            }],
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
    async fn posts_an_embed_shaped_payload() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/hook"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let notifier =
            DiscordNotifier::new(HttpSender::for_tests(), format!("{}/hook", server.uri()));
        notifier.notify(&sample_event()).await.expect("notify");
    }

    #[tokio::test]
    async fn the_embed_title_uses_the_shared_cleared_shape() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(|req: &Request| {
                let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
                body["embeds"][0]["title"] == "[Critical] Endpoint down - cleared"
            })
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let mut event = sample_event();
        event.resolved = true;
        let notifier = DiscordNotifier::new(HttpSender::for_tests(), server.uri());
        notifier.notify(&event).await.expect("notify");
    }

    #[tokio::test]
    async fn request_body_contains_an_embeds_array_with_the_summary() {
        let server = MockServer::start().await;
        let event = sample_event();
        let expected_summary = event.summary.clone();
        Mock::given(method("POST"))
            .and(move |req: &Request| {
                let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
                body["embeds"][0]["description"] == expected_summary
            })
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let notifier = DiscordNotifier::new(HttpSender::for_tests(), server.uri());
        notifier.notify(&event).await.expect("notify");
    }

    #[tokio::test]
    async fn non_2xx_surfaces_as_notifier_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(400))
            .mount(&server)
            .await;
        let notifier = DiscordNotifier::new(HttpSender::for_tests(), server.uri());
        let err = notifier.notify(&sample_event()).await.unwrap_err();
        assert!(matches!(
            err,
            NotifierError::RemoteRejected { status: 400, .. }
        ));
    }
}
