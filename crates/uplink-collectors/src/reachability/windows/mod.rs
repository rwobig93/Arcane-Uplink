//! Windows reachability probers (item 2-6).
//!
//! - [`TrippyProber`] - privileged (agent as LocalSystem / Administrator):
//!   ICMP/UDP/TCP, Paris/Dublin. Shared with Linux, see `linux/trippy.rs`.
//! - [`IcmpEchoProber`] - degraded (unelevated UI): `IcmpSendEcho2` /
//!   `Icmp6SendEcho2` with a per-hop TTL, ICMP only.

mod icmp;
#[path = "../linux/trippy.rs"]
mod trippy;

pub use icmp::IcmpEchoProber;
pub use trippy::TrippyProber;
