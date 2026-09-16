//! Non-privileged network table snapshot: `GetExtendedTcpTable` / `GetExtendedUdpTable`
//! (owner-PID mode), for both IPv4 and IPv6.
//!
//! This is the reconciliation/fallback data source referenced throughout the
//! spike results doc: it needs no special privilege (no admin, no
//! "Performance Log Users") and works identically whether or not the ETW
//! session in `etwnet.rs` is available.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde::Serialize;
use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6TABLE_OWNER_PID, MIB_TCP6ROW_OWNER_PID,
    MIB_TCPTABLE_OWNER_PID, MIB_TCPROW_OWNER_PID, MIB_UDP6TABLE_OWNER_PID,
    MIB_UDP6ROW_OWNER_PID, MIB_UDPTABLE_OWNER_PID, MIB_UDPROW_OWNER_PID, TCP_TABLE_OWNER_PID_ALL,
    UDP_TABLE_OWNER_PID,
};

#[derive(Debug, Clone, Serialize)]
pub struct TcpConn {
    pub local_addr: IpAddr,
    pub local_port: u16,
    pub remote_addr: IpAddr,
    pub remote_port: u16,
    pub state: u32,
    pub pid: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct UdpConn {
    pub local_addr: IpAddr,
    pub local_port: u16,
    pub pid: u32,
}

fn be_port(raw: u32) -> u16 {
    u16::from_be((raw & 0xffff) as u16)
}

fn v4(raw: u32) -> IpAddr {
    IpAddr::V4(Ipv4Addr::from(raw.to_ne_bytes()))
}

fn v6(raw: [u8; 16]) -> IpAddr {
    IpAddr::V6(Ipv6Addr::from(raw))
}

/// Calls `GetExtendedTcpTable` for both address families, growing the buffer
/// until it fits (the API reports the required size via `ERROR_INSUFFICIENT_BUFFER`).
pub fn snapshot_tcp() -> Vec<TcpConn> {
    let mut out = Vec::new();
    out.extend(snapshot_tcp4());
    out.extend(snapshot_tcp6());
    out
}

fn snapshot_tcp4() -> Vec<TcpConn> {
    let mut size: u32 = 0;
    let mut buf: Vec<u8>;
    unsafe {
        let _ = GetExtendedTcpTable(
            None,
            &mut size,
            false,
            AF_INET.0 as u32,
            TCP_TABLE_OWNER_PID_ALL,
            0,
        );
        buf = vec![0u8; size as usize];
        loop {
            let ret = GetExtendedTcpTable(
                Some(buf.as_mut_ptr() as *mut _),
                &mut size,
                false,
                AF_INET.0 as u32,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            );
            if ret == 0 {
                break;
            }
            // ERROR_INSUFFICIENT_BUFFER (122): size was updated, retry.
            if ret == 122 {
                buf = vec![0u8; size as usize];
                continue;
            }
            return Vec::new();
        }
        let table = &*(buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID);
        let n = table.dwNumEntries as usize;
        let rows = std::slice::from_raw_parts(table.table.as_ptr() as *const MIB_TCPROW_OWNER_PID, n);
        rows.iter()
            .map(|r| TcpConn {
                local_addr: v4(r.dwLocalAddr),
                local_port: be_port(r.dwLocalPort),
                remote_addr: v4(r.dwRemoteAddr),
                remote_port: be_port(r.dwRemotePort),
                state: r.dwState,
                pid: r.dwOwningPid,
            })
            .collect()
    }
}

fn snapshot_tcp6() -> Vec<TcpConn> {
    let mut size: u32 = 0;
    let mut buf: Vec<u8>;
    unsafe {
        let _ = GetExtendedTcpTable(
            None,
            &mut size,
            false,
            AF_INET6.0 as u32,
            TCP_TABLE_OWNER_PID_ALL,
            0,
        );
        buf = vec![0u8; size as usize];
        loop {
            let ret = GetExtendedTcpTable(
                Some(buf.as_mut_ptr() as *mut _),
                &mut size,
                false,
                AF_INET6.0 as u32,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            );
            if ret == 0 {
                break;
            }
            if ret == 122 {
                buf = vec![0u8; size as usize];
                continue;
            }
            return Vec::new();
        }
        let table = &*(buf.as_ptr() as *const MIB_TCP6TABLE_OWNER_PID);
        let n = table.dwNumEntries as usize;
        let rows =
            std::slice::from_raw_parts(table.table.as_ptr() as *const MIB_TCP6ROW_OWNER_PID, n);
        rows.iter()
            .map(|r| TcpConn {
                local_addr: v6(r.ucLocalAddr),
                local_port: be_port(r.dwLocalPort),
                remote_addr: v6(r.ucRemoteAddr),
                remote_port: be_port(r.dwRemotePort),
                state: r.dwState,
                pid: r.dwOwningPid,
            })
            .collect()
    }
}

pub fn snapshot_udp() -> Vec<UdpConn> {
    let mut out = Vec::new();
    out.extend(snapshot_udp4());
    out.extend(snapshot_udp6());
    out
}

fn snapshot_udp4() -> Vec<UdpConn> {
    let mut size: u32 = 0;
    let mut buf: Vec<u8>;
    unsafe {
        let _ = GetExtendedUdpTable(None, &mut size, false, AF_INET.0 as u32, UDP_TABLE_OWNER_PID, 0);
        buf = vec![0u8; size as usize];
        loop {
            let ret = GetExtendedUdpTable(
                Some(buf.as_mut_ptr() as *mut _),
                &mut size,
                false,
                AF_INET.0 as u32,
                UDP_TABLE_OWNER_PID,
                0,
            );
            if ret == 0 {
                break;
            }
            if ret == 122 {
                buf = vec![0u8; size as usize];
                continue;
            }
            return Vec::new();
        }
        let table = &*(buf.as_ptr() as *const MIB_UDPTABLE_OWNER_PID);
        let n = table.dwNumEntries as usize;
        let rows = std::slice::from_raw_parts(table.table.as_ptr() as *const MIB_UDPROW_OWNER_PID, n);
        rows.iter()
            .map(|r| UdpConn {
                local_addr: v4(r.dwLocalAddr),
                local_port: be_port(r.dwLocalPort),
                pid: r.dwOwningPid,
            })
            .collect()
    }
}

fn snapshot_udp6() -> Vec<UdpConn> {
    let mut size: u32 = 0;
    let mut buf: Vec<u8>;
    unsafe {
        let _ = GetExtendedUdpTable(None, &mut size, false, AF_INET6.0 as u32, UDP_TABLE_OWNER_PID, 0);
        buf = vec![0u8; size as usize];
        loop {
            let ret = GetExtendedUdpTable(
                Some(buf.as_mut_ptr() as *mut _),
                &mut size,
                false,
                AF_INET6.0 as u32,
                UDP_TABLE_OWNER_PID,
                0,
            );
            if ret == 0 {
                break;
            }
            if ret == 122 {
                buf = vec![0u8; size as usize];
                continue;
            }
            return Vec::new();
        }
        let table = &*(buf.as_ptr() as *const MIB_UDP6TABLE_OWNER_PID);
        let n = table.dwNumEntries as usize;
        let rows =
            std::slice::from_raw_parts(table.table.as_ptr() as *const MIB_UDP6ROW_OWNER_PID, n);
        rows.iter()
            .map(|r| UdpConn {
                local_addr: v6(r.ucLocalAddr),
                local_port: be_port(r.dwLocalPort),
                pid: r.dwOwningPid,
            })
            .collect()
    }
}
