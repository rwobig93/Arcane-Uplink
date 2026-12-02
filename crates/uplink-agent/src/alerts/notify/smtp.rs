//! SMTP notifier (`lettre`, rustls crypto provider). One `Message` per
//! alert event, sent via the channel's configured host/port/TLS mode; the
//! password is the channel's secret (`ChannelKind::Smtp` - "Password is the
//! secret").
//!
//! SMTP has no URL, so its destination goes through the shared guard by
//! host and port - when the channel is saved *and* again immediately before
//! every send (review finding F2).

use std::sync::Arc;

use async_trait::async_trait;
use lettre::message::Message;
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
use uplink_core::net_guard::NetGuard;
use uplink_proto::alerts::SmtpTls;

use crate::alerts::lifecycle::AlertEvent;
use crate::alerts::notify::{Notifier, NotifierError};
use crate::alerts::wording::Wording;

/// Abstraction over `lettre`'s async transport so tests can substitute an
/// in-process recorder for a real SMTP connection - see this module's tests
/// ("mock SMTP server" per the item brief, satisfied by substituting the
/// transport this notifier talks to rather than standing up a TCP server).
#[async_trait]
pub(crate) trait MailTransport: Send + Sync {
    async fn send(&self, message: Message) -> Result<(), String>;
}

#[async_trait]
impl MailTransport for AsyncSmtpTransport<Tokio1Executor> {
    async fn send(&self, message: Message) -> Result<(), String> {
        AsyncTransport::send(self, message)
            .await
            .map(|_| ())
            .map_err(|err| err.to_string())
    }
}

pub struct SmtpNotifier {
    transport: Arc<dyn MailTransport>,
    guard: NetGuard,
    host: String,
    port: u16,
    from: String,
    to: Vec<String>,
}

impl SmtpNotifier {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        guard: NetGuard,
        host: &str,
        port: u16,
        tls: SmtpTls,
        username: Option<String>,
        password: Option<String>,
        from: String,
        to: Vec<String>,
    ) -> Result<Self, NotifierError> {
        let mut builder = match tls {
            SmtpTls::Implicit => AsyncSmtpTransport::<Tokio1Executor>::relay(host)
                .map_err(|err| NotifierError::Config(err.to_string()))?,
            SmtpTls::StartTls => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(host)
                .map_err(|err| NotifierError::Config(err.to_string()))?,
            SmtpTls::None => AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host),
        };
        builder = builder.port(port);
        if let (Some(username), Some(password)) = (username, password) {
            builder = builder.credentials(Credentials::new(username, password));
        }
        Ok(Self {
            transport: Arc::new(builder.build()),
            guard,
            host: host.to_string(),
            port,
            from,
            to,
        })
    }

    #[cfg(test)]
    pub(crate) fn with_transport(
        transport: Arc<dyn MailTransport>,
        guard: NetGuard,
        host: &str,
        port: u16,
        from: String,
        to: Vec<String>,
    ) -> Self {
        Self {
            transport,
            guard,
            host: host.to_string(),
            port,
            from,
            to,
        }
    }
}

#[async_trait]
impl Notifier for SmtpNotifier {
    async fn notify(&self, event: &AlertEvent) -> Result<(), NotifierError> {
        // Re-checked per send, not only when the channel was saved: the host
        // may resolve somewhere new by now (F2, rebinding).
        self.guard.check_host(&self.host, self.port).await?;
        let subject = Wording::notification_title(event.severity, &event.rule_name, event.resolved);
        let from = self
            .from
            .parse()
            .map_err(|err| NotifierError::Config(format!("invalid from address: {err}")))?;
        let mut builder = Message::builder().from(from).subject(subject);
        for to in &self.to {
            let mailbox = to
                .parse()
                .map_err(|err| NotifierError::Config(format!("invalid to address: {err}")))?;
            builder = builder.to(mailbox);
        }
        let message = builder
            .body(event.summary.clone())
            .map_err(|err| NotifierError::Smtp(err.to_string()))?;
        self.transport
            .send(message)
            .await
            .map_err(NotifierError::Smtp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::notify::test_support::sample_event;
    use parking_lot::Mutex;
    use uplink_core::net_guard::{AddressClass, GuardError, GuardPolicy};

    /// Records every `formatted()` message instead of sending it anywhere -
    /// see this module's doc comment on why a hand-rolled `MailTransport`
    /// double is used over guessing a very-recently-released `lettre`
    /// version's exact stub-transport introspection API.
    #[derive(Default)]
    struct RecordingTransport {
        sent: Mutex<Vec<Vec<u8>>>,
    }

    #[async_trait]
    impl MailTransport for RecordingTransport {
        async fn send(&self, message: Message) -> Result<(), String> {
            self.sent.lock().push(message.formatted());
            Ok(())
        }
    }

    /// The fixture "server" is a loopback literal, which needs the opt-in.
    fn lan_guard() -> NetGuard {
        NetGuard::new(GuardPolicy::strict().with_private_networks())
    }

    fn notifier(transport: Arc<dyn MailTransport>, guard: NetGuard) -> SmtpNotifier {
        SmtpNotifier::with_transport(
            transport,
            guard,
            "127.0.0.1",
            25,
            "uplink@example.com".to_string(),
            vec!["me@example.com".to_string()],
        )
    }

    #[tokio::test]
    async fn sends_exactly_one_message_per_alert_event() {
        let transport = Arc::new(RecordingTransport::default());
        notifier(transport.clone(), lan_guard())
            .notify(&sample_event())
            .await
            .expect("notify");

        let sent = transport.sent.lock();
        assert_eq!(sent.len(), 1);
        let formatted = String::from_utf8_lossy(&sent[0]);
        assert!(formatted.contains("me@example.com"));
        assert!(formatted.contains(&sample_event().summary));
    }

    #[tokio::test]
    async fn the_subject_uses_the_shared_alert_shape() {
        let transport = Arc::new(RecordingTransport::default());
        notifier(transport.clone(), lan_guard())
            .notify(&sample_event())
            .await
            .expect("notify");

        let sent = transport.sent.lock();
        let formatted = String::from_utf8_lossy(&sent[0]);
        assert!(
            formatted.contains("Subject: [Critical] Endpoint down - alert"),
            "{formatted}"
        );
    }

    #[tokio::test]
    async fn transport_errors_surface_as_notifier_error_not_panic() {
        struct AlwaysFails;
        #[async_trait]
        impl MailTransport for AlwaysFails {
            async fn send(&self, _message: Message) -> Result<(), String> {
                Err("connection refused".to_string())
            }
        }
        let err = notifier(Arc::new(AlwaysFails), lan_guard())
            .notify(&sample_event())
            .await
            .unwrap_err();
        assert!(matches!(err, NotifierError::Smtp(_)));
    }

    /// F2: the SMTP host is validated before every send, so a channel that
    /// was saved against one answer cannot deliver to an internal host later.
    #[tokio::test]
    async fn an_internal_host_is_refused_before_the_transport_is_used() {
        let transport = Arc::new(RecordingTransport::default());
        let err = notifier(transport.clone(), NetGuard::strict())
            .notify(&sample_event())
            .await
            .unwrap_err();

        assert!(
            matches!(
                err,
                NotifierError::Destination(GuardError::BlockedAddress {
                    class: AddressClass::Loopback
                })
            ),
            "{err}"
        );
        assert!(
            transport.sent.lock().is_empty(),
            "nothing may be sent to a refused destination"
        );
        assert!(!err.to_string().contains("127.0.0.1"), "{err}");
    }
}
