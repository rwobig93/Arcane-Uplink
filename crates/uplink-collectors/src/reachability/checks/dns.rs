//! DNS resolution check executor (item 5-2 step 5).

use std::net::IpAddr;
use std::time::Instant;

use hickory_resolver::config::ResolverOpts;
use hickory_resolver::proto::rr::{RData, RecordType};
use hickory_resolver::Resolver;
use uplink_core::checks::CheckContext;
use uplink_core::net_guard::NetGuard;
use uplink_proto::reachability::DnsRecordType;

use crate::reachability::common::ProbeError;

const NOERROR: &str = "NOERROR";
const NXDOMAIN: &str = "NXDOMAIN";

/// Resolves `host` for one record type through the host's own resolver,
/// exposing `[DNS_RCODE]`, `[BODY]` (the record values, one per line),
/// `[IP]` and `[RESPONSE_TIME]`.
///
/// `NXDOMAIN` is an observation, not an error: a condition decides whether a
/// missing name is a failure. The system resolver is used deliberately - a
/// DNS check should measure what this host actually resolves, not what some
/// hardcoded public resolver returns.
pub struct DnsCheck<'a> {
    host: &'a str,
    record: DnsRecordType,
}

impl<'a> DnsCheck<'a> {
    pub fn new(host: &'a str, record: DnsRecordType) -> Self {
        Self { host, record }
    }

    fn record_type(&self) -> RecordType {
        match self.record {
            DnsRecordType::A => RecordType::A,
            DnsRecordType::Aaaa => RecordType::AAAA,
            DnsRecordType::Cname => RecordType::CNAME,
            DnsRecordType::Mx => RecordType::MX,
            DnsRecordType::Ns => RecordType::NS,
            DnsRecordType::Txt => RecordType::TXT,
        }
    }

    pub async fn run(&self, guard: &NetGuard) -> Result<CheckContext, ProbeError> {
        guard
            .validate_host(self.host)
            .map_err(|err| ProbeError::Resolve(err.to_string()))?;
        let mut options = ResolverOpts::default();
        options.timeout = guard.policy().timeout();
        options.attempts = 1;
        let resolver = Resolver::builder_tokio()
            .map_err(|_| ProbeError::Resolve("no system DNS configuration".into()))?
            .with_options(options)
            .build()
            .map_err(|_| ProbeError::Resolve("could not build the DNS resolver".into()))?;

        let started = Instant::now();
        let mut context = CheckContext::new();
        match resolver.lookup(self.host, self.record_type()).await {
            Ok(lookup) => {
                context.response_time = Some(started.elapsed());
                context.dns_rcode = Some(NOERROR.to_string());
                let values: Vec<String> = lookup
                    .answers()
                    .iter()
                    .map(|record| record.data.to_string())
                    .collect();
                context.ip = lookup
                    .answers()
                    .iter()
                    .find_map(|record| match &record.data {
                        RData::A(address) => Some(IpAddr::V4(address.0)),
                        RData::AAAA(address) => Some(IpAddr::V6(address.0)),
                        _ => None,
                    });
                context.connected = Some(!values.is_empty());
                Ok(context.with_body(values.join("\n")))
            }
            Err(err) if err.is_nx_domain() => {
                context.response_time = Some(started.elapsed());
                context.dns_rcode = Some(NXDOMAIN.to_string());
                context.connected = Some(false);
                Ok(context.with_body(String::new()))
            }
            // Deliberately not the resolver's own error text: keep third-party
            // strings out of a Read-tier field (finding F1).
            Err(_) => Err(ProbeError::Resolve(format!(
                "{:?} lookup failed",
                self.record
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use uplink_core::net_guard::GuardPolicy;

    use super::*;

    #[test]
    fn every_record_type_maps_to_its_wire_type() {
        let cases = [
            (DnsRecordType::A, RecordType::A),
            (DnsRecordType::Aaaa, RecordType::AAAA),
            (DnsRecordType::Cname, RecordType::CNAME),
            (DnsRecordType::Mx, RecordType::MX),
            (DnsRecordType::Ns, RecordType::NS),
            (DnsRecordType::Txt, RecordType::TXT),
        ];
        for (configured, expected) in cases {
            assert_eq!(
                DnsCheck::new("example.com", configured).record_type(),
                expected
            );
        }
    }

    #[tokio::test]
    async fn the_guard_refuses_a_private_address_literal_without_the_opt_in() {
        let err = DnsCheck::new("10.0.0.1", DnsRecordType::A)
            .run(&NetGuard::new(GuardPolicy::service_check()))
            .await
            .expect_err("private literals are refused by default");
        assert!(matches!(err, ProbeError::Resolve(_)), "got {err:?}");

        // The opt-in lets a deliberate LAN check through the first gate.
        let opted_in = NetGuard::new(GuardPolicy::service_check().with_private_networks());
        assert!(opted_in.validate_host("10.0.0.1").is_ok());
    }
}
