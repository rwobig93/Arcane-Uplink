//! Live flows grouped by remote host instead of by app.

use std::collections::HashMap;
use std::net::IpAddr;

use uplink_proto::network::{FlowStat, RemoteEndpoint};

use super::encrypted_dns::host_label;

#[derive(Debug, Clone, PartialEq)]
pub struct HostAggregate {
    /// One row per distinct remote IP, regardless of port or app.
    pub key: IpAddr,
    pub remote: RemoteEndpoint,
    pub host_label: String,
    pub encrypted_dns: bool,
    /// `None` once any contributing flow has an unknown count: a partial sum would understate.
    pub bytes_sent: Option<u64>,
    pub bytes_recv: Option<u64>,
    pub connection_count: u64,
    pub app_identity_ids: Vec<String>,
}

fn add(total: Option<u64>, value: Option<u64>) -> Option<u64> {
    Some(total?.saturating_add(value?))
}

/// Groups by remote IP (not IP and port): a host is reached over many ports and connections,
/// and the view is host-centric. Rows keep the order hosts first appear in.
pub fn aggregate_flows_by_host(flows: &[FlowStat]) -> Vec<HostAggregate> {
    let mut rows: Vec<HostAggregate> = Vec::new();
    let mut index: HashMap<IpAddr, usize> = HashMap::new();

    for flow in flows {
        let key = flow.remote.ip;
        match index.get(&key) {
            None => {
                let label = host_label(&flow.remote);
                index.insert(key, rows.len());
                rows.push(HostAggregate {
                    key,
                    remote: flow.remote.clone(),
                    host_label: label.text,
                    encrypted_dns: label.encrypted,
                    bytes_sent: flow.bytes_sent,
                    bytes_recv: flow.bytes_recv,
                    connection_count: flow.connection_count,
                    app_identity_ids: vec![flow.app.app_identity_id.clone()],
                });
            }
            Some(&at) => {
                let row = &mut rows[at];
                row.bytes_sent = add(row.bytes_sent, flow.bytes_sent);
                row.bytes_recv = add(row.bytes_recv, flow.bytes_recv);
                row.connection_count = row.connection_count.saturating_add(flow.connection_count);
                if !row.app_identity_ids.contains(&flow.app.app_identity_id) {
                    row.app_identity_ids.push(flow.app.app_identity_id.clone());
                }
            }
        }
    }
    rows
}

#[cfg(test)]
pub(crate) mod tests {
    use uplink_proto::network::{AppRef, Direction, HostSource, Transport};

    use super::*;

    pub(crate) fn flow() -> FlowStat {
        FlowStat {
            app: AppRef {
                app_identity_id: "app-1".into(),
                display_name: "App One".into(),
                exe_path: None,
                pid: Some(1),
                services: vec![],
                systemd_unit: None,
                system_process: false,
            },
            transport: Transport::Tcp,
            direction: Direction::Outbound,
            remote: RemoteEndpoint::new(
                "1.2.3.4".parse().unwrap(),
                443,
                Some("example.com".into()),
                HostSource::DnsObserved,
            ),
            bytes_sent: Some(100),
            bytes_recv: Some(200),
            tx_bps: Some(1.0),
            rx_bps: Some(2.0),
            connection_count: 1,
            first_seen_unix_ms: 0,
            last_seen_unix_ms: 0,
            idle_secs: None,
        }
    }

    fn with_app(app: &str, sent: Option<u64>, recv: Option<u64>) -> FlowStat {
        let mut f = flow();
        f.app.app_identity_id = app.into();
        f.bytes_sent = sent;
        f.bytes_recv = recv;
        f
    }

    fn with_remote(ip: &str) -> FlowStat {
        let mut f = flow();
        f.remote = RemoteEndpoint::new(ip.parse().unwrap(), 443, None, HostSource::None);
        f
    }

    #[test]
    fn groups_flows_by_remote_ip_across_apps() {
        let rows = aggregate_flows_by_host(&[
            with_app("app-1", Some(100), Some(200)),
            with_app("app-2", Some(50), Some(25)),
        ]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].bytes_sent, Some(150));
        assert_eq!(rows[0].bytes_recv, Some(225));
        assert_eq!(rows[0].connection_count, 2);
        assert_eq!(rows[0].app_identity_ids, vec!["app-1", "app-2"]);
    }

    #[test]
    fn keeps_separate_hosts_as_separate_rows() {
        let rows = aggregate_flows_by_host(&[with_remote("1.1.1.1"), with_remote("2.2.2.2")]);
        let mut keys: Vec<String> = rows.iter().map(|r| r.key.to_string()).collect();
        keys.sort();
        assert_eq!(keys, vec!["1.1.1.1", "2.2.2.2"]);
    }

    #[test]
    fn never_sums_an_unknown_count_into_a_real_one() {
        let rows = aggregate_flows_by_host(&[
            with_app("app-1", Some(100), Some(200)),
            with_app("app-1", None, None),
        ]);
        assert_eq!(rows[0].bytes_sent, None);
        assert_eq!(rows[0].bytes_recv, None);
    }

    #[test]
    fn badges_encrypted_dns_on_the_aggregate_label() {
        let rows = aggregate_flows_by_host(&[with_remote("9.9.9.9")]);
        assert!(rows[0].encrypted_dns);
    }
}
