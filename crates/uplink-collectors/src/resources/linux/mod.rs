//! Linux resources collector. sysinfo (via
//! [`sampler::LinuxResourceSampler`]) covers CPU/memory/disk/network/
//! process/uptime/load average; `psi` reads PSI pressure
//! (`/proc/pressure/*`, or the agent's own cgroup v2 pressure files where
//! the system-wide ones are not exposed); `hwmon` reads temperature/fan sensors; `amdgpu`
//! and `nvml` cover AMD/NVIDIA GPUs; `fdinfo` adds per-process GPU engine
//! time for the processes actually being returned; `smart` reads disk health
//! through a root helper that runs `smartctl`. `dmi_memory` reads the memory speed udev
//! publishes for DMI. `net_link` reads link speed from
//! `/sys/class/net` and the primary interface from `/proc/net/*route` on a
//! slow cadence.

mod amdgpu;
mod dmi_memory;
mod fdinfo;
mod hwmon;
mod meminfo;
mod net_link;
mod nvml;
mod process_table;
mod psi;
mod sampler;
pub mod smart;
mod taskstats;

pub use meminfo::LinuxMemoryBreakdown;
pub use sampler::LinuxResourceSampler;
