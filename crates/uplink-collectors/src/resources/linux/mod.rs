//! Linux resources collector. sysinfo (via
//! [`sampler::LinuxResourceSampler`]) covers CPU/memory/disk/network/
//! process/uptime/load average; `psi` reads PSI pressure
//! (`/proc/pressure/*`); `cgroup` extends the same PSI file format to
//! per-systemd-unit cgroup v2 pressure (parsed and tested, not yet wired to
//! a snapshot field - the frozen `uplink-proto` resources types have no home
//! for per-unit data yet); `hwmon` reads temperature/fan sensors; `amdgpu`
//! and `nvml` cover AMD/NVIDIA GPUs; `fdinfo` adds per-process GPU engine
//! time for the processes actually being returned; `smart` is a privileged,
//! optional `smartctl` subprocess. `dmi_memory` reads the memory speed udev
//! publishes for DMI. `net_link` reads link speed from
//! `/sys/class/net` and the primary interface from `/proc/net/*route` on a
//! slow cadence.

mod amdgpu;
mod cgroup;
mod dmi_memory;
mod fdinfo;
mod hwmon;
mod net_link;
mod nvml;
mod psi;
mod sampler;
mod smart;

pub use sampler::LinuxResourceSampler;
