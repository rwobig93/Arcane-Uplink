//! Linux reachability probers (item 2-6).
//!
//! - [`TrippyProber`] - privileged (agent with `CAP_NET_RAW`): ICMP/UDP/TCP,
//!   Paris/Dublin. `windows/mod.rs` includes the same file.
//! - [`DatagramIcmpProber`] - degraded (unprivileged UI): ICMP datagram
//!   sockets, ICMP only.

mod icmp;
mod trippy;

pub use icmp::DatagramIcmpProber;
pub use trippy::TrippyProber;
