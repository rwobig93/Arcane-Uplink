//! Condition-based service checks over reachability targets.
//!
//! A [`CheckPlan`] is compiled from a `Target` at configuration time: every
//! condition is parsed, the volume bounds are range-checked and the
//! destination is vetted by the shared [`NetGuard`], so a bad check is
//! *refused* with a `BadRequest` rather than silently clamped (security
//! review finding F3).
//!
//! The guard is `uplink_core::net_guard`, the same one the agent's alert
//! channels use; the differences are [`GuardPolicy`] values
//! ([`GuardPolicy::service_check`] plus the target's own opt-ins), never a
//! separate implementation.
//!
//! Executing a plan yields a [`CheckRun`], which the engine folds into the
//! ordinary `ProbeRun`/analyzer path. That is deliberate: check failures then
//! raise the same `EndpointDown`/`EndpointRecovered` events that every
//! existing alert rule and notification channel already matches, with no
//! change to the alert engine.
//!
//! Two rules protect a `Read`-tier caller (finding F1):
//! - no third-party error string is ever stored - executors map failures onto
//!   [`ProbeError`] with their own wording;
//! - a condition that reads `[BODY]` reports only its own source text, never
//!   the observed value, because the evaluator's reason embeds it.

pub mod dns;
#[cfg(feature = "https-checks")]
pub mod http;
pub mod tcp;
#[cfg(feature = "https-checks")]
pub mod tls;
pub mod url_contract;

use std::time::Duration;

use thiserror::Error;
use uplink_core::checks::dsl::{Condition, ParseError, PlaceholderKind};
use uplink_core::checks::CheckContext;
use uplink_core::net_guard::{
    validate_condition_count, validate_interval_secs, CheckedDestination, GuardError, GuardPolicy,
    NetGuard, ProxyRouter, SafeUrl,
};
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::reachability::{CheckKind, ProbeFailure, ProbeFailureKind, ServiceCheck, Target};

pub use url_contract::WriteOnlyUrl;

use super::common::ProbeError;

/// Why a check configuration was refused.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CheckConfigError {
    #[error("condition {index} `{source_text}`: {error}")]
    Condition {
        index: usize,
        source_text: String,
        error: ParseError,
    },
    #[error(transparent)]
    Guard(#[from] GuardError),
    /// `url_set` asked to keep a stored URL that does not exist.
    #[error("there is no stored URL to keep for this check; enter the URL")]
    NoStoredUrl,
}

impl From<CheckConfigError> for RemoteError {
    fn from(err: CheckConfigError) -> Self {
        RemoteError::new(ErrorCode::BadRequest, err.to_string())
    }
}

/// A validated, ready-to-run service check.
#[derive(Debug)]
pub struct CheckPlan {
    kind: CheckKind,
    host: String,
    conditions: Vec<Condition>,
    guard: NetGuard,
    /// Present for HTTP checks only; never rendered with its query string.
    url: Option<SafeUrl>,
}

impl CheckPlan {
    /// Validates a target's check. `Ok(None)` when it has none.
    pub fn compile(target: &Target) -> Result<Option<Self>, CheckConfigError> {
        let Some(check) = &target.check else {
            return Ok(None);
        };
        validate_interval_secs(target.ping_interval_secs)?;
        validate_condition_count(check.conditions.len())?;
        let guard =
            NetGuard::new(Self::destination_policy(check).with_timeout_ms(target.timeout_ms)?);

        let mut conditions = Vec::with_capacity(check.conditions.len());
        for (index, source) in check.conditions.iter().enumerate() {
            let parsed = Condition::parse(source).map_err(|error| CheckConfigError::Condition {
                index,
                source_text: source.clone(),
                error,
            })?;
            conditions.push(parsed);
        }

        let url = match &check.kind {
            CheckKind::Http { url, .. } => Some(guard.validate_url(url)?),
            _ => {
                guard.validate_host(&target.host)?;
                None
            }
        };

        Ok(Some(Self {
            kind: check.kind.clone(),
            host: target.host.trim().to_string(),
            conditions,
            guard,
            url,
        }))
    }

    /// Which destinations `check` may reach. The per-target opt-ins are the
    /// only way this differs from the service-check policy, and neither of
    /// them reaches reserved space.
    pub fn destination_policy(check: &ServiceCheck) -> GuardPolicy {
        let mut policy = GuardPolicy::service_check();
        if check.allow_private_networks {
            policy = policy.with_private_networks();
        }
        if check.allow_plaintext_http {
            policy = policy.with_plaintext_http();
        }
        policy
    }

    pub fn conditions(&self) -> &[Condition] {
        &self.conditions
    }

    /// Scheme, host, port and path for an HTTP check - never the query
    /// string, which is where tokens live.
    pub fn destination(&self) -> String {
        match &self.url {
            Some(url) => url.redacted(),
            None => self.host.clone(),
        }
    }

    /// Runs the check. Only HTTP checks may go through `proxy`; the others
    /// always connect directly.
    pub async fn execute(&self, proxy: &ProxyRouter) -> CheckRun {
        #[cfg(not(feature = "https-checks"))]
        let _ = proxy;
        let observed = match &self.kind {
            CheckKind::TcpPort { port } => {
                tcp::TcpPortCheck::new(&self.host, *port)
                    .run(&self.guard)
                    .await
            }
            CheckKind::Dns { record } => {
                dns::DnsCheck::new(&self.host, *record)
                    .run(&self.guard)
                    .await
            }
            #[cfg(feature = "https-checks")]
            CheckKind::Http { method, .. } => match &self.url {
                Some(url) => {
                    http::HttpCheck::new(url, *method)
                        .run(&self.guard, proxy)
                        .await
                }
                None => Err(ProbeError::Io("HTTP check has no validated URL".into())),
            },
            #[cfg(feature = "https-checks")]
            CheckKind::Tls { port } => tls::TlsCheck::new(&self.host, *port).run(&self.guard).await,
            #[cfg(not(feature = "https-checks"))]
            CheckKind::Http { .. } | CheckKind::Tls { .. } => Err(ProbeError::Io(
                "HTTP and TLS checks are not compiled into this build".into(),
            )),
        };
        match observed {
            Ok(context) => {
                let failed = self.failures(&context);
                CheckRun {
                    context,
                    failed,
                    error: None,
                }
            }
            Err(error) => CheckRun {
                context: CheckContext::new(),
                failed: Vec::new(),
                error: Some(error),
            },
        }
    }

    /// One reason per condition that did not pass.
    ///
    /// A condition reading `[BODY]` reports only its own text: the
    /// evaluator's reason embeds the observed value, and a response body must
    /// never reach a `Read`-tier caller.
    fn failures(&self, context: &CheckContext) -> Vec<String> {
        self.conditions
            .iter()
            .filter_map(|condition| {
                let evaluation = condition.evaluate(context);
                if evaluation.passed {
                    return None;
                }
                let names_body = condition.placeholders().contains(&PlaceholderKind::Body);
                match evaluation.reason {
                    Some(reason) if !names_body => Some(reason),
                    _ => Some(format!("`{condition}` did not hold")),
                }
            })
            .collect()
    }
}

/// What one executed check observed.
#[derive(Debug)]
pub struct CheckRun {
    pub context: CheckContext,
    /// Empty when every condition passed.
    pub failed: Vec<String>,
    /// Set when the check could not be completed at all.
    pub error: Option<ProbeError>,
}

impl CheckRun {
    pub fn passed(&self) -> bool {
        self.error.is_none() && self.failed.is_empty()
    }

    pub fn response_time(&self) -> Option<Duration> {
        self.context.response_time
    }

    /// `None` when the check passed.
    pub fn failure(&self) -> Option<ProbeFailure> {
        if let Some(error) = &self.error {
            return Some(error.to_failure());
        }
        if self.failed.is_empty() {
            return None;
        }
        Some(ProbeFailure {
            // A new `ProbeFailureKind` variant would break the agent's
            // exhaustive store-label table, so a failed condition reuses `Io`
            // and carries its reason in the message.
            kind: ProbeFailureKind::Io,
            message: self.failed.join("; "),
        })
    }
}

/// Resolves `host` and re-applies the guard to every resolved address - the
/// second gate, which closes DNS rebinding - returning the destination the
/// caller must pin its connection to.
///
/// This is a pure error mapping onto [`ProbeError`]; it skips no check.
pub(crate) async fn resolve_guarded(
    host: &str,
    port: u16,
    guard: &NetGuard,
) -> Result<CheckedDestination, ProbeError> {
    guard
        .check_host(host, port)
        .await
        .map_err(|err| ProbeError::Resolve(err.to_string()))
}

#[cfg(test)]
mod tests {
    use uplink_proto::reachability::{DnsRecordType, HttpMethod, ServiceCheck};

    use super::*;

    fn target_with(check: ServiceCheck) -> Target {
        Target::new("t", "example.com").with_check(check)
    }

    fn http(url: &str, conditions: &[&str]) -> ServiceCheck {
        ServiceCheck::new(
            CheckKind::Http {
                url: url.into(),
                method: HttpMethod::Get,
            },
            conditions.iter().copied(),
        )
    }

    #[test]
    fn a_target_without_a_check_compiles_to_nothing() {
        assert!(CheckPlan::compile(&Target::new("t", "example.com"))
            .expect("no check is valid")
            .is_none());
    }

    #[test]
    fn a_valid_check_compiles_with_its_conditions() {
        let plan = CheckPlan::compile(&target_with(http(
            "https://example.com/health",
            &["[STATUS] == 200", "[RESPONSE_TIME] < 500"],
        )))
        .expect("valid")
        .expect("a plan");
        assert_eq!(plan.conditions().len(), 2);
        assert_eq!(plan.destination(), "https://example.com/health");
    }

    #[test]
    fn a_malformed_condition_names_the_offending_token() {
        let err = CheckPlan::compile(&target_with(http(
            "https://example.com",
            &["[STATUS] == 200", "[STATUS] =! 200"],
        )))
        .expect_err("malformed conditions are refused");
        match err {
            CheckConfigError::Condition { index, error, .. } => {
                assert_eq!(index, 1);
                assert!(!error.token.is_empty(), "the token is named");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn ssrf_destinations_are_refused_unless_the_target_opts_in() {
        for url in [
            "https://127.0.0.1/admin",
            "https://169.254.169.254/latest/meta-data",
            "https://10.0.0.1/",
            "https://[::1]/",
        ] {
            let err = CheckPlan::compile(&target_with(http(url, &["[STATUS] == 200"])))
                .expect_err("{url} must be refused");
            assert!(matches!(
                err,
                CheckConfigError::Guard(GuardError::BlockedAddress { .. })
            ));
        }

        let mut check = http("https://127.0.0.1/admin", &["[STATUS] == 200"]);
        check.allow_private_networks = true;
        assert!(CheckPlan::compile(&target_with(check)).is_ok());
    }

    /// The LAN opt-in reaches a user's own network, never reserved space.
    #[test]
    fn the_lan_opt_in_does_not_unlock_reserved_ranges() {
        for url in [
            "https://240.0.0.1/",
            "https://224.0.0.1/",
            "https://255.255.255.255/",
            "https://0.0.0.0/",
            "https://192.0.2.1/",
        ] {
            let mut check = http(url, &["[STATUS] == 200"]);
            check.allow_private_networks = true;
            let err = CheckPlan::compile(&target_with(check))
                .expect_err("reserved space stays refused under the opt-in");
            assert!(
                matches!(
                    err,
                    CheckConfigError::Guard(GuardError::BlockedAddress { .. })
                ),
                "{url}: {err}"
            );
        }
    }

    #[test]
    fn plaintext_and_non_http_schemes_are_refused_by_default() {
        let err = CheckPlan::compile(&target_with(http(
            "http://example.com",
            &["[STATUS] == 200"],
        )))
        .expect_err("plaintext is refused");
        assert!(matches!(
            err,
            CheckConfigError::Guard(GuardError::Scheme { .. })
        ));

        let err = CheckPlan::compile(&target_with(http(
            "file:///etc/passwd",
            &["[STATUS] == 200"],
        )))
        .expect_err("non-http schemes are refused");
        assert!(matches!(
            err,
            CheckConfigError::Guard(GuardError::Scheme { .. })
        ));
    }

    #[test]
    fn volume_bounds_are_refused_rather_than_clamped() {
        let mut target = target_with(http("https://example.com", &["[STATUS] == 200"]));
        target.ping_interval_secs = 1;
        assert!(matches!(
            CheckPlan::compile(&target).expect_err("too frequent"),
            CheckConfigError::Guard(GuardError::OutOfRange {
                field: "interval_secs",
                ..
            })
        ));

        let mut target = target_with(http("https://example.com", &["[STATUS] == 200"]));
        target.timeout_ms = 0;
        assert!(matches!(
            CheckPlan::compile(&target).expect_err("timeout too small"),
            CheckConfigError::Guard(GuardError::OutOfRange {
                field: "timeout_ms",
                ..
            })
        ));

        let target = target_with(http("https://example.com", &[]));
        assert!(matches!(
            CheckPlan::compile(&target).expect_err("a check needs a condition"),
            CheckConfigError::Guard(GuardError::OutOfRange {
                field: "conditions",
                ..
            })
        ));
    }

    #[test]
    fn a_failed_body_condition_never_echoes_the_body() {
        let secret = "session=hunter2 and other confidential content";
        let plan = CheckPlan::compile(&target_with(http(
            "https://example.com",
            &["[BODY] == healthy", "[STATUS] == 200"],
        )))
        .expect("valid")
        .expect("a plan");

        let context = CheckContext {
            status: Some(503),
            ..CheckContext::new()
        }
        .with_body(secret);
        let failures = plan.failures(&context);
        assert_eq!(failures.len(), 2);
        assert!(
            !failures.iter().any(|reason| reason.contains("hunter2")),
            "the response body must never reach a Read-tier field: {failures:?}"
        );
        assert!(failures[0].contains("[BODY] == healthy"));
        // A non-body condition may still report what it observed.
        assert!(failures[1].contains("503"));
    }

    #[test]
    fn a_dns_check_vets_its_host_and_reports_a_bare_destination() {
        let plan = CheckPlan::compile(&target_with(ServiceCheck::new(
            CheckKind::Dns {
                record: DnsRecordType::A,
            },
            ["[DNS_RCODE] == NOERROR"],
        )))
        .expect("valid")
        .expect("a plan");
        assert_eq!(plan.destination(), "example.com");

        let mut loopback = Target::new("t", "127.0.0.1");
        loopback.check = Some(ServiceCheck::new(
            CheckKind::TcpPort { port: 22 },
            ["[CONNECTED] == true"],
        ));
        assert!(matches!(
            CheckPlan::compile(&loopback).expect_err("loopback is refused"),
            CheckConfigError::Guard(GuardError::BlockedAddress { .. })
        ));
    }
}
