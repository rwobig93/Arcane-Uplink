//! Windows reachability probers (items 2-6, 20-9).
//!
//! - [`WindowsPrivilegedProber`] - privileged (agent as LocalSystem /
//!   Administrator): ICMP through [`IcmpEchoProber`], TCP/UDP through
//!   [`TrippyProber`]. trippy's raw-socket ICMP receive is dropped by the
//!   default Windows firewall, see `privileged.rs`.
//! - [`TrippyProber`] - trippy-core: ICMP/UDP/TCP, Paris/Dublin. Shared with
//!   Linux, see `linux/trippy.rs`.
//! - [`IcmpEchoProber`] - `IcmpSendEcho2` / `Icmp6SendEcho2` with a per-hop
//!   TTL, ICMP only; alone it is the degraded (unelevated UI) prober.

mod icmp;
mod privileged;
#[path = "../linux/trippy.rs"]
mod trippy;

pub use icmp::IcmpEchoProber;
pub use privileged::WindowsPrivilegedProber;
pub use trippy::TrippyProber;
