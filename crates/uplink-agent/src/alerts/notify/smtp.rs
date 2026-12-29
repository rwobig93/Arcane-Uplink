//! SMTP notifier (`lettre`, rustls crypto provider). One `Message` per
//! alert event, sent via the channel's configured host/port/TLS mode; the
//! password is the channel's secret (`ChannelKind::Smtp` - "Password is the
//! secret").
//!
//! SMTP has no URL, so its destination goes through the shared guard by
//! host and port - when the channel is saved *and* again immediately before
//! every send (review finding F2). The connection goes to the addresses that
//! passed; the host name only names the server in the TLS handshake.
//!
//! Mail differs from the other channels in three ways: a mail server on this
//! computer is allowed, one on the local network is allowed when the channel
//! says so, and a password is never sent without encryption except to this
//! computer.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use lettre::message::Message;
use lettre::transport::smtp::authentication::{Credentials, DEFAULT_MECHANISMS};
use lettre::transport::smtp::client::{AsyncSmtpConnection, TlsParameters};
use lettre::transport::smtp::extension::ClientId;
use parking_lot::Mutex;
use uplink_core::net_guard::{CheckedDestination, GuardError, NetGuard};
use uplink_proto::alerts::SmtpTls;

use crate::alerts::lifecycle::AlertEvent;
use crate::alerts::notify::{Notifier, NotifierError};
use crate::alerts::wording::Wording;

/// Longest wait for the connection and for each reply.
const REPLY_TIMEOUT: Duration = Duration::from_secs(60);

/// Hands one message to the mail server at `server`; tests substitute a
/// recorder.
#[async_trait]
pub(crate) trait MailTransport: Send + Sync {
    async fn send(&self, server: &CheckedDestination, message: Message) -> Result<(), String>;
}

enum Encryption {
    None,
    StartTls(TlsParameters),
    Implicit(TlsParameters),
}

/// One connection per message. Built on `lettre`'s connection rather than its
/// transport, which takes a host name and looks it up itself.
struct SmtpClient {
    encryption: Encryption,
    credentials: Option<Credentials>,
}

impl SmtpClient {
    fn new(
        host: &str,
        tls: SmtpTls,
        credentials: Option<Credentials>,
    ) -> Result<Self, NotifierError> {
        // The guard reads the host the same way.
        let host = host.trim().trim_matches(['[', ']']);
        let parameters = || {
            TlsParameters::new(host.to_string())
                .map_err(|err| NotifierError::Config(err.to_string()))
        };
        Ok(Self {
            encryption: match tls {
                SmtpTls::None => Encryption::None,
                SmtpTls::StartTls => Encryption::StartTls(parameters()?),
                SmtpTls::Implicit => Encryption::Implicit(parameters()?),
            },
            credentials,
        })
    }

    async fn deliver(
        &self,
        server: &CheckedDestination,
        message: &Message,
    ) -> Result<(), lettre::transport::smtp::Error> {
        let hello = ClientId::default();
        let implicit = match &self.encryption {
            Encryption::Implicit(parameters) => Some(parameters.clone()),
            Encryption::None | Encryption::StartTls(_) => None,
        };
        let mut connection = AsyncSmtpConnection::connect_tokio1(
            server.socket_addresses().as_slice(),
            Some(REPLY_TIMEOUT),
            &hello,
            implicit,
            None,
        )
        .await?;
        if let Encryption::StartTls(parameters) = &self.encryption {
            connection.starttls(parameters.clone(), &hello).await?;
        }
        if let Some(credentials) = &self.credentials {
            connection.auth(DEFAULT_MECHANISMS, credentials).await?;
        }
        connection
            .send(message.envelope(), &message.formatted())
            .await?;
        connection.abort().await;
        Ok(())
    }
}

#[async_trait]
impl MailTransport for SmtpClient {
    async fn send(&self, server: &CheckedDestination, message: Message) -> Result<(), String> {
        self.deliver(server, &message)
            .await
            .map_err(|err| err.to_string())
    }
}

/// The user name and password of a mail channel.
#[derive(Default)]
pub struct MailLogin {
    pub username: Option<String>,
    pub password: Option<String>,
}

pub struct SmtpNotifier {
    transport: Arc<dyn MailTransport>,
    guard: NetGuard,
    host: String,
    port: u16,
    from: String,
    to: Vec<String>,
    /// The channel has a password to send and no encryption.
    exposes_password: bool,
    /// The channel signs in and has no password to do it with.
    password_missing: bool,
    problem: Mutex<Option<String>>,
}

impl SmtpNotifier {
    /// `guard` is the one every channel uses; mail adds this computer to it,
    /// and the local network when `allow_private_networks` is set.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        guard: NetGuard,
        host: &str,
        port: u16,
        tls: SmtpTls,
        login: MailLogin,
        from: String,
        to: Vec<String>,
        allow_private_networks: bool,
    ) -> Result<Self, NotifierError> {
        let password_missing = login.password.is_none()
            && login.username.as_ref().is_some_and(|name| !name.is_empty());
        let credentials = match (login.username, login.password) {
            (Some(username), Some(password)) => Some(Credentials::new(username, password)),
            _ => None,
        };
        let mut policy = guard.policy().with_this_computer();
        if allow_private_networks {
            policy = policy.with_private_networks();
        }
        Ok(Self {
            exposes_password: tls == SmtpTls::None && credentials.is_some(),
            password_missing,
            transport: Arc::new(SmtpClient::new(host, tls, credentials)?),
            guard: guard.with_policy(policy),
            host: host.to_string(),
            port,
            from,
            to,
            problem: Mutex::new(None),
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
            exposes_password: false,
            password_missing: false,
            problem: Mutex::new(None),
        }
    }

    /// Looks the server up and decides whether this channel may send to it.
    /// A refusal that lasts until the channel is changed becomes its
    /// [`Notifier::problem`].
    pub(crate) async fn check(&self) -> Result<CheckedDestination, NotifierError> {
        let found = self.guard.check_host(&self.host, self.port).await;
        let checked = match found {
            // Also when the lookup failed: this computer is known without a
            // network, so a name that is not found is not this computer.
            _ if self.exposes_password
                && !matches!(&found, Ok(server) if server.is_this_computer()) =>
            {
                Err(NotifierError::PasswordWithoutEncryption)
            }
            Err(GuardError::BlockedAddress { class }) if class.is_private_network() => {
                Err(NotifierError::MailServerOnLocalNetwork)
            }
            Ok(_) if self.password_missing => Err(NotifierError::PasswordMissing),
            other => other.map_err(NotifierError::from),
        };
        match &checked {
            Ok(_) => *self.problem.lock() = None,
            Err(NotifierError::Destination(
                GuardError::ResolutionFailed | GuardError::Unresolvable,
            )) => {}
            Err(refusal) => *self.problem.lock() = Some(refusal.to_string()),
        }
        checked
    }
}

#[async_trait]
impl Notifier for SmtpNotifier {
    async fn notify(&self, event: &AlertEvent) -> Result<(), NotifierError> {
        // Re-checked per send, not only when the channel was saved: the host
        // may resolve somewhere new by now (F2, rebinding).
        let server = self.check().await?;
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
            .send(&server, message)
            .await
            .map_err(|err| match server.is_public() {
                true => NotifierError::Smtp(err),
                // The server's own words, or whether anything listens at all,
                // would let a caller look into other devices and services.
                false => NotifierError::LocalMailServerFailed,
            })
    }

    fn problem(&self) -> Option<String> {
        self.problem.lock().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::notify::test_support::sample_event;
    use uplink_core::net_guard::GuardPolicy;

    /// Records every `formatted()` message instead of sending it anywhere -
    /// the sessions themselves are tested against a fake server in
    /// `alerts::service::tests::mail`.
    #[derive(Default)]
    struct RecordingTransport {
        sent: Mutex<Vec<Vec<u8>>>,
    }

    #[async_trait]
    impl MailTransport for RecordingTransport {
        async fn send(&self, _server: &CheckedDestination, message: Message) -> Result<(), String> {
            self.sent.lock().push(message.formatted());
            Ok(())
        }
    }

    /// The fixture "server" is a local network literal, which needs the opt-in.
    fn lan_guard() -> NetGuard {
        NetGuard::new(GuardPolicy::strict().with_private_networks())
    }

    fn notifier(transport: Arc<dyn MailTransport>, guard: NetGuard) -> SmtpNotifier {
        SmtpNotifier::with_transport(
            transport,
            guard,
            "192.168.1.9",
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
            async fn send(
                &self,
                _server: &CheckedDestination,
                _message: Message,
            ) -> Result<(), String> {
                Err("connection refused".to_string())
            }
        }
        let err = notifier(Arc::new(AlwaysFails), lan_guard())
            .notify(&sample_event())
            .await
            .unwrap_err();
        assert!(matches!(err, NotifierError::LocalMailServerFailed), "{err}");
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
            matches!(err, NotifierError::MailServerOnLocalNetwork),
            "{err}"
        );
        assert!(
            transport.sent.lock().is_empty(),
            "nothing may be sent to a refused destination"
        );
        assert!(!err.to_string().contains("192.168"), "{err}");
    }
}
