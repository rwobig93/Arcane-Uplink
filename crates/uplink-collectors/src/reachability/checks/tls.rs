//! TLS certificate expiry check executor, behind the
//! `https-checks` feature.
//!
//! Certificates are verified normally against the webpki root store. That is
//! deliberate: the point of the check is to warn *before* expiry
//! (`[CERTIFICATE_EXPIRATION] > 168h`), so an already-expired or untrusted
//! certificate should fail the handshake and fail the check, rather than be
//! read through a verifier that accepts anything.
//!
//! An expired certificate therefore leaves `[CERTIFICATE_EXPIRATION]`
//! unknown rather than negative or zero, and a condition referencing it fails
//! instead of comparing against a fabricated value.

use std::sync::Arc;
use std::time::Instant;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use uplink_core::checks::CheckContext;
use uplink_core::net_guard::NetGuard;
use x509_parser::certificate::X509Certificate;
use x509_parser::prelude::FromDer;

use super::resolve_guarded;
use crate::reachability::common::ProbeError;

/// Handshakes with `host:port` and exposes `[CERTIFICATE_EXPIRATION]`,
/// `[CONNECTED]`, `[RESPONSE_TIME]` and `[IP]`.
pub struct TlsCheck<'a> {
    host: &'a str,
    port: u16,
}

impl<'a> TlsCheck<'a> {
    pub fn new(host: &'a str, port: u16) -> Self {
        Self { host, port }
    }

    pub async fn run(&self, guard: &NetGuard) -> Result<CheckContext, ProbeError> {
        let timeout = guard.policy().timeout();
        // The connection is pinned to the address the guard approved, so a
        // second resolution cannot swap it.
        let destination = resolve_guarded(self.host, self.port, guard).await?;
        let address = destination.pinned();
        let server_name = ServerName::try_from(self.host.to_string()).map_err(|_| {
            ProbeError::Io(format!("'{}' is not a valid TLS server name", self.host))
        })?;

        let roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        // The provider is named explicitly: other crates in the agent enable the
        // `ring` backend too, which makes rustls refuse to pick a default.
        let config = ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|e| ProbeError::Io(format!("TLS configuration failed: {e}")))?
        .with_root_certificates(roots)
        .with_no_client_auth();
        let connector = TlsConnector::from(Arc::new(config));

        let started = Instant::now();
        let mut context = CheckContext::new();
        context.ip = Some(address.ip());
        context.connected = Some(false);

        let stream = tokio::time::timeout(timeout, TcpStream::connect(address))
            .await
            .map_err(|_| ProbeError::Timeout)?
            .map_err(|_| {
                ProbeError::Io(format!("could not connect to {}:{}", self.host, self.port))
            })?;
        // Never the rustls error text: keep third-party strings out of a
        // stored, Read-tier field (security review finding F1).
        let tls = tokio::time::timeout(timeout, connector.connect(server_name, stream))
            .await
            .map_err(|_| ProbeError::Timeout)?
            .map_err(|_| ProbeError::Io(format!("TLS handshake with {} failed", self.host)))?;

        context.connected = Some(true);
        context.response_time = Some(started.elapsed());

        let (_, connection) = tls.get_ref();
        let certificate = connection
            .peer_certificates()
            .and_then(|chain| chain.first())
            .ok_or_else(|| ProbeError::Io("peer presented no certificate".into()))?;
        let (_, parsed) = X509Certificate::from_der(certificate)
            .map_err(|_| ProbeError::Io("peer certificate could not be parsed".into()))?;
        // `time_to_expiration` is already `None` once the certificate has
        // expired, and the conversion drops any negative remainder, so
        // `[CERTIFICATE_EXPIRATION]` stays unknown rather than becoming a
        // misleading zero.
        context.certificate_expiration = parsed
            .validity()
            .time_to_expiration()
            .and_then(|remaining| std::time::Duration::try_from(remaining).ok());
        Ok(context)
    }
}

#[cfg(test)]
mod tests {
    use uplink_core::net_guard::GuardPolicy;

    use super::*;

    #[tokio::test]
    async fn the_guard_refuses_a_link_local_destination() {
        let err = TlsCheck::new("169.254.169.254", 443)
            .run(&NetGuard::new(GuardPolicy::service_check()))
            .await
            .expect_err("link-local is refused");
        assert!(matches!(err, ProbeError::Resolve(_)), "got {err:?}");
    }

    #[tokio::test]
    async fn a_closed_loopback_port_reports_a_connection_failure_not_a_panic() {
        let guard = NetGuard::new(GuardPolicy::service_check().with_private_networks());
        // Port 1 on loopback is not listening in any sane environment.
        let err = TlsCheck::new("127.0.0.1", 1)
            .run(&guard)
            .await
            .expect_err("nothing is listening");
        assert!(
            matches!(err, ProbeError::Io(_) | ProbeError::Timeout),
            "got {err:?}"
        );
    }
}
