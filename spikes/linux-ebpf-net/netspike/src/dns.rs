//! DNS visibility investigation (plan step 10): checks whether
//! systemd-resolved's varlink `io.systemd.Resolve.Monitor` interface is
//! reachable. Only a reachability probe (connect to the well-known Unix
//! socket) - a real implementation would follow up with the varlink
//! handshake + `Subscribe` call, which is out of scope here since the probe
//! is expected to fail in every environment this spike could actually test
//! (a systemd-less container) - see results doc "DNS visibility findings".
//!
//! The eBPF-side alternative (parsing port-53 traffic) is NOT wired up in
//! this spike build: `netspike-ebpf`'s UDP hooks intentionally don't
//! extract ports (see `netspike-ebpf/src/main.rs`), so there is currently
//! no way to filter for port 53 specifically. Both approaches are also
//! blind to DNS-over-HTTPS (port 443, indistinguishable from other HTTPS
//! traffic without TLS SNI/ALPN inspection) - noted explicitly per the
//! plan.

use std::os::unix::net::UnixStream;
use std::path::Path;

pub const RESOLVED_MONITOR_SOCKET: &str = "/run/systemd/resolve/io.systemd.Resolve.Monitor";

#[derive(Debug, PartialEq, Eq)]
pub enum DnsMonitorFeasibility {
    /// Connected successfully - a live systemd-resolved varlink monitor
    /// socket is reachable (expected only on a systemd-managed host with
    /// systemd-resolved running, not in a plain container).
    Available,
    /// The socket path doesn't exist (expected in a container with no
    /// systemd/resolved running - this is the actual result observed
    /// during this spike, see results doc).
    SocketMissing,
    /// The socket exists but connecting failed (permissions, stale socket,
    /// resolved not actually listening, etc).
    ConnectFailed(String),
}

pub fn check_varlink_resolve_monitor() -> DnsMonitorFeasibility {
    let path = Path::new(RESOLVED_MONITOR_SOCKET);
    if !path.exists() {
        return DnsMonitorFeasibility::SocketMissing;
    }
    match UnixStream::connect(path) {
        Ok(_) => DnsMonitorFeasibility::Available,
        Err(e) => DnsMonitorFeasibility::ConnectFailed(e.to_string()),
    }
}
