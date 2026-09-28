//! Windows resources collector (item 2-1). sysinfo (via
//! [`sampler::WindowsResourceSampler`]) covers CPU/memory/disk/network/
//! process/uptime; PDH (`pdh`, `gpu`) covers `\GPU Engine(*)` and
//! `\GPU Process Memory(*)`, expanding wildcard instances and parsing
//! `pid_<PID>` out of them without ever calling into WMI on the poll loop.
//! `nvml` adds optional NVIDIA detail (name/temperature/total memory) when
//! `nvml.dll` is present. CPU temperatures come from `pawnio` (item 5-1).
//! `net_link` reads link speed and the primary (default route) interface
//! through IP Helper on a slow cadence (item 20-1).

mod dxgi;
mod gpu;
mod net_link;
mod nvml;
pub mod pawnio;
mod pdh;
mod sampler;

pub use sampler::WindowsResourceSampler;
