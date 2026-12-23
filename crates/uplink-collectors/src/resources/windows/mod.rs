//! Windows resources collector. sysinfo (via
//! [`sampler::WindowsResourceSampler`]) covers CPU/memory/disk/network/
//! process/uptime; PDH (`pdh`, `gpu`) covers `\GPU Engine(*)` and
//! `\GPU Process Memory(*)`, expanding wildcard instances and parsing
//! `pid_<PID>` out of them without ever calling into WMI on the poll loop.
//! `nvml` adds optional NVIDIA detail (name/temperature/total memory) when
//! `nvml.dll` is present. CPU temperatures come from `thermal_zone`.
//! Drive temperatures come from `drive_temp` (storage IOCTL, SSD/NVMe only);
//! battery pack temperatures come from `battery_temp` (battery IOCTL).
//! The CPU package temperature comes from `cpu_die_temp` when PawnIO is
//! installed (privileged agent only).
//! `net_link` reads link speed and the primary (default route) interface
//! through IP Helper on a slow cadence.
//! `memory` reads the system memory breakdown (pools, page lists, compressed
//! store) only when the resources service is asked for it.

mod battery_temp;
mod cpu_die_temp;
mod d3dkmt;
mod drive_temp;
mod dxgi;
mod gpu;
mod memory;
mod net_link;
mod nvml;
mod pawnio_diagnosis;
mod pdh;
mod pressure;
mod process_table;
mod sampler;
mod smbios;
mod thermal_zone;

pub use memory::WindowsMemoryBreakdown;
pub use sampler::WindowsResourceSampler;
