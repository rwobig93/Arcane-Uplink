//! [`WriteOnlyUrl`]: an HTTP service check's URL is write-only over IPC
//! (item 4-6), the same contract `alerts::ChannelView::secret_set` gives a
//! notifier secret.
//!
//! A check URL may carry `user:password@` or a token in its query string, and
//! `ReadCommand::Targets`/`Target` are `Read` tier - reachable by any admitted
//! client and by the local REST API. So the agent keeps the full URL, uses it
//! server-side for execution, and only ever hands out
//! [`SafeUrl::redacted`](uplink_core::net_guard::SafeUrl::redacted) plus
//! `ServiceCheck::url_set`. The edit form echoes `url_set` back to keep the
//! stored URL, which is what stops an unchanged re-save from overwriting it
//! with its own redacted form.

use uplink_core::net_guard::NetGuard;
use uplink_proto::reachability::{CheckKind, ServiceCheck};

use super::{CheckConfigError, CheckPlan};

/// Both directions of the write-only URL contract on a [`ServiceCheck`].
pub trait WriteOnlyUrl {
    /// Rewrites the check into its `Read`-tier form: an HTTP URL becomes its
    /// redacted display form and `url_set` becomes `true`.
    ///
    /// Redaction goes through the check's own egress guard, because only the
    /// guard can mint a `SafeUrl`. A stored URL the guard refuses - embedded
    /// credentials written by an older build, say - fails closed to an empty
    /// string rather than being rendered some other way.
    fn redact_for_read(&mut self);

    /// Applies `url_set` on `UpsertTarget`: when set, the URL stored for this
    /// target replaces whatever `url` was sent. The flag never persists.
    fn keep_stored_url(&mut self, stored: Option<&ServiceCheck>) -> Result<(), CheckConfigError>;
}

impl WriteOnlyUrl for ServiceCheck {
    fn redact_for_read(&mut self) {
        let guard = NetGuard::new(CheckPlan::destination_policy(self));
        let CheckKind::Http { url, .. } = &mut self.kind else {
            self.url_set = false;
            return;
        };
        *url = guard
            .validate_url(url)
            .map(|safe| safe.redacted())
            .unwrap_or_default();
        self.url_set = true;
    }

    fn keep_stored_url(&mut self, stored: Option<&ServiceCheck>) -> Result<(), CheckConfigError> {
        let keep = std::mem::take(&mut self.url_set);
        let CheckKind::Http { url, .. } = &mut self.kind else {
            return Ok(());
        };
        if !keep {
            return Ok(());
        }
        match stored.map(|check| &check.kind) {
            Some(CheckKind::Http { url: stored, .. }) => {
                url.clone_from(stored);
                Ok(())
            }
            _ => Err(CheckConfigError::NoStoredUrl),
        }
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::reachability::{DnsRecordType, HttpMethod};

    use super::*;

    const SECRET_URL: &str = "https://api.example.com:8443/v1/health?token=s3cr3t-token&x=1";

    fn http(url: &str) -> ServiceCheck {
        ServiceCheck::new(
            CheckKind::Http {
                url: url.into(),
                method: HttpMethod::Get,
            },
            ["[STATUS] == 200"],
        )
    }

    fn url_of(check: &ServiceCheck) -> &str {
        match &check.kind {
            CheckKind::Http { url, .. } => url,
            other => panic!("not an HTTP check: {other:?}"),
        }
    }

    #[test]
    fn the_read_form_keeps_scheme_host_port_and_path_but_no_query() {
        let mut check = http(SECRET_URL);
        check.redact_for_read();
        assert_eq!(url_of(&check), "https://api.example.com:8443/v1/health");
        assert!(check.url_set);
        assert!(!format!("{check:?}").contains("s3cr3t-token"));
    }

    /// The guard refuses userinfo, so such a URL can only come from storage
    /// written another way - and then nothing of it is rendered at all.
    #[test]
    fn a_stored_url_with_credentials_fails_closed_to_empty() {
        let mut check = http("https://user:password@api.example.com/v1?token=s3cr3t-token");
        check.redact_for_read();
        assert_eq!(url_of(&check), "");
        assert!(check.url_set, "the UI still learns a URL is stored");
    }

    #[test]
    fn non_http_checks_have_no_url_and_never_claim_one() {
        let mut check = ServiceCheck::new(
            CheckKind::Dns {
                record: DnsRecordType::A,
            },
            ["[DNS_RCODE] == NOERROR"],
        );
        check.url_set = true;
        let expected_kind = check.kind.clone();
        check.redact_for_read();
        assert!(!check.url_set);
        assert_eq!(check.kind, expected_kind);
    }

    #[test]
    fn url_set_keeps_the_stored_url_exactly_and_never_persists() {
        let stored = http(SECRET_URL);
        let mut incoming = stored.clone();
        incoming.redact_for_read();
        incoming.keep_stored_url(Some(&stored)).expect("kept");
        assert_eq!(url_of(&incoming), SECRET_URL);
        assert!(!incoming.url_set);
    }

    #[test]
    fn a_new_url_replaces_the_stored_one() {
        let stored = http(SECRET_URL);
        let mut incoming = http("https://status.example.org/ping");
        incoming.keep_stored_url(Some(&stored)).expect("replaced");
        assert_eq!(url_of(&incoming), "https://status.example.org/ping");
    }

    #[test]
    fn keeping_a_url_that_is_not_stored_is_refused() {
        let tcp = ServiceCheck::new(CheckKind::TcpPort { port: 443 }, ["[CONNECTED] == true"]);
        for stored in [None, Some(&tcp)] {
            let mut incoming = http("https://api.example.com/v1/health");
            incoming.url_set = true;
            assert_eq!(
                incoming.keep_stored_url(stored),
                Err(CheckConfigError::NoStoredUrl)
            );
        }
    }
}
