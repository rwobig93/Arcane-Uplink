//! `NETLINK_SOCK_DIAG` (`INET_DIAG`) fallback/comparison path (plan step 9):
//! dumps IPv4 sockets for a given protocol and sums `tcp_info`
//! `bytes_acked`/`bytes_received` across all of them, for comparison against
//! the eBPF map's totals over the same window.
//!
//! Deliberately IPv4-only and system-wide (no per-pid/per-cgroup breakdown -
//! `sock_diag` reports `uid`/`inode` per socket, not cgroup id, so getting a
//! per-cgroup breakdown here would need a second inode->pid->cgroup lookup
//! pass; out of scope for this spike's comparison, see results doc).

use anyhow::{Context, Result};
use netlink_packet_core::{NetlinkHeader, NetlinkMessage, NetlinkPayload, NLM_F_DUMP, NLM_F_REQUEST};
use netlink_packet_sock_diag::{
    constants::*,
    inet::{nlas::Nla, ExtensionFlags, InetRequest, SocketId, StateFlags},
    SockDiagMessage,
};
use netlink_sys::{protocols::NETLINK_SOCK_DIAG, Socket, SocketAddr};

#[derive(Debug, Clone, Copy, Default)]
pub struct SockDiagTotals {
    pub bytes_acked: u64,
    pub bytes_received: u64,
    pub sockets: u32,
}

/// Dumps all IPv4 sockets for `protocol` (`IPPROTO_TCP`/`IPPROTO_UDP` from
/// `netlink_packet_sock_diag::constants`) and sums the `TcpInfo` NLA's
/// `bytes_acked`/`bytes_received` across every socket returned. UDP dumps
/// generally won't carry a populated `TcpInfo` NLA (those counters are
/// TCP-specific) - included anyway for completeness/symmetry with the eBPF
/// side, expect zeros for UDP in the results table.
pub fn dump_totals(protocol: u8) -> Result<SockDiagTotals> {
    let mut socket = Socket::new(NETLINK_SOCK_DIAG).context("open NETLINK_SOCK_DIAG socket")?;
    socket.bind_auto().context("bind netlink socket")?;
    socket
        .connect(&SocketAddr::new(0, 0))
        .context("connect netlink socket to kernel")?;

    let mut nl_hdr = NetlinkHeader::default();
    nl_hdr.flags = NLM_F_REQUEST | NLM_F_DUMP;
    let mut packet = NetlinkMessage::new(
        nl_hdr,
        SockDiagMessage::InetRequest(InetRequest {
            family: AF_INET,
            protocol,
            extensions: ExtensionFlags::INFO,
            states: StateFlags::all(),
            socket_id: SocketId::new_v4(),
        })
        .into(),
    );
    packet.finalize();
    let mut buf = vec![0; packet.header.length as usize];
    packet.serialize(&mut buf[..]);
    socket
        .send(&buf[..], 0)
        .context("send sock_diag dump request")?;

    let mut totals = SockDiagTotals::default();
    let mut receive_buffer = vec![0u8; 1 << 16];
    'outer: while let Ok(size) = socket.recv(&mut &mut receive_buffer[..], 0) {
        let mut offset = 0;
        loop {
            let bytes = &receive_buffer[offset..size];
            let rx_packet = <NetlinkMessage<SockDiagMessage>>::deserialize(bytes)
                .context("deserialize sock_diag response")?;
            match rx_packet.payload {
                NetlinkPayload::InnerMessage(SockDiagMessage::InetResponse(resp)) => {
                    totals.sockets += 1;
                    for nla in resp.nlas.iter() {
                        if let Nla::TcpInfo(info) = nla {
                            totals.bytes_acked += info.bytes_acked;
                            totals.bytes_received += info.bytes_received;
                        }
                    }
                }
                NetlinkPayload::Done(_) => break 'outer,
                NetlinkPayload::Error(err) => {
                    anyhow::bail!("sock_diag netlink error: {err:?}");
                }
                _ => {}
            }
            let len = rx_packet.header.length as usize;
            if len == 0 {
                break;
            }
            offset += len;
            if offset >= size {
                break;
            }
        }
    }
    Ok(totals)
}
