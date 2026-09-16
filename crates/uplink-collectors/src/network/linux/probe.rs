//! Environment capability probe and source selection.
//!
//! [`EnvProbe::gather`] reads the live system; [`SourcePlan::select`] is a
//! pure function over an [`EnvProbe`] so every unavailability reason (old
//! kernel, no BTF, lockdown, missing capabilities, container) is testable
//! without a kernel.

use std::path::Path;

use uplink_core::collector::PrivilegeMode;

use super::procfs::{self, ProcFs};

pub const CAP_NET_RAW: u32 = 13;
pub const CAP_SYS_ADMIN: u32 = 21;
pub const CAP_PERFMON: u32 = 38;
pub const CAP_BPF: u32 = 39;

pub const BTF_PATH: &str = "/sys/kernel/btf/vmlinux";
pub const LOCKDOWN_PATH: &str = "/sys/kernel/security/lockdown";
pub const RESOLVED_MONITOR_SOCKET: &str = "/run/systemd/resolve/io.systemd.Resolve.Monitor";

/// eBPF floor (BPF_PROG_TYPE_TRACING + ring of helpers used).
pub const MIN_KERNEL: KernelVersion = KernelVersion::new(5, 8, 0);
/// Oldest kernel in the supported/tested range.
pub const RECOMMENDED_KERNEL: KernelVersion = KernelVersion::new(5, 15, 0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct KernelVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl KernelVersion {
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Parses `uname -r` / `/proc/sys/kernel/osrelease`
    /// (`6.6.87.2-microsoft-standard-WSL2`, `5.15.0-91-generic`).
    pub fn parse(release: &str) -> Option<Self> {
        let numeric = release
            .trim()
            .split(|c: char| !(c.is_ascii_digit() || c == '.'))
            .next()?;
        let mut parts = numeric.split('.').map(|p| p.parse::<u32>());
        let major = parts.next()?.ok()?;
        let minor = parts.next()?.ok()?;
        let patch = parts.next().and_then(Result::ok).unwrap_or(0);
        Some(Self::new(major, minor, patch))
    }
}

impl std::fmt::Display for KernelVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lockdown {
    None,
    Integrity,
    Confidentiality,
    /// securityfs not mounted / no LSM: treated as `None`.
    Unknown,
}

impl Lockdown {
    /// `none [integrity] confidentiality` -> `Integrity`.
    pub fn parse(contents: &str) -> Self {
        let selected = contents
            .split_ascii_whitespace()
            .find_map(|w| w.strip_prefix('[')?.strip_suffix(']'));
        match selected {
            Some("none") => Lockdown::None,
            Some("integrity") => Lockdown::Integrity,
            Some("confidentiality") => Lockdown::Confidentiality,
            _ => Lockdown::Unknown,
        }
    }
}

/// Facts the selection depends on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvProbe {
    pub kernel_release: String,
    pub btf_present: bool,
    pub lockdown: Lockdown,
    pub effective_caps: u64,
    pub euid: u32,
    pub in_container: bool,
    /// An eBPF object was found (embedded or `UPLINK_EBPF_OBJECT`).
    pub ebpf_object_available: bool,
    pub resolved_monitor_socket: bool,
}

impl EnvProbe {
    pub fn gather(proc: &ProcFs, ebpf_object_available: bool) -> Self {
        let status = proc.self_status().unwrap_or_default();
        let proc1_cgroup = proc.read("1/cgroup").unwrap_or_default();
        Self {
            kernel_release: proc
                .read("sys/kernel/osrelease")
                .unwrap_or_default()
                .trim()
                .to_string(),
            btf_present: Path::new(BTF_PATH).exists(),
            lockdown: std::fs::read_to_string(LOCKDOWN_PATH)
                .map(|c| Lockdown::parse(&c))
                .unwrap_or(Lockdown::Unknown),
            effective_caps: procfs::parse_cap_eff(&status).unwrap_or(0),
            euid: procfs::parse_effective_uid(&status).unwrap_or(u32::MAX),
            in_container: detect_container(
                Path::new("/.dockerenv").exists(),
                Path::new("/run/.containerenv").exists(),
                &proc1_cgroup,
            ),
            ebpf_object_available,
            resolved_monitor_socket: Path::new(RESOLVED_MONITOR_SOCKET).exists(),
        }
    }

    pub fn has_cap(&self, cap: u32) -> bool {
        self.effective_caps & (1u64 << cap) != 0
    }

    /// `CAP_BPF` + `CAP_PERFMON`, or `CAP_SYS_ADMIN` (pre-5.8 split).
    pub fn has_bpf_caps(&self) -> bool {
        (self.has_cap(CAP_BPF) && self.has_cap(CAP_PERFMON)) || self.has_cap(CAP_SYS_ADMIN)
    }

    pub fn kernel(&self) -> Option<KernelVersion> {
        KernelVersion::parse(&self.kernel_release)
    }
}

pub fn detect_container(dockerenv: bool, containerenv: bool, proc1_cgroup: &str) -> bool {
    dockerenv
        || containerenv
        || ["docker", "kubepods", "libpod", "lxc", "containerd"]
            .iter()
            .any(|m| proc1_cgroup.contains(m))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlowBackend {
    /// eBPF programs: all processes, byte counts.
    Ebpf,
    /// `NETLINK_SOCK_DIAG` `tcp_info`: acked/received bytes.
    SockDiag,
    /// `/proc/net/{tcp,udp}{,6}`: endpoints only.
    ProcNet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DnsBackend {
    ResolvedMonitor,
    RawCapture,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourcePlan {
    /// Flow sources in preference order; the first that starts wins.
    pub flow: Vec<FlowBackend>,
    pub dns: Vec<DnsBackend>,
    /// Why eBPF was not selected (empty when it was).
    pub ebpf_blockers: Vec<String>,
    /// Non-blocking caveats (e.g. untested kernel range).
    pub warnings: Vec<String>,
}

impl SourcePlan {
    pub fn select(probe: &EnvProbe, mode: PrivilegeMode) -> Self {
        let mut blockers = Vec::new();
        let mut warnings = Vec::new();
        if mode == PrivilegeMode::Degraded {
            blockers.push("running unprivileged (agent not connected)".to_string());
        } else {
            match probe.kernel() {
                None => blockers.push(format!(
                    "unrecognised kernel release '{}'",
                    probe.kernel_release
                )),
                Some(v) if v < MIN_KERNEL => blockers.push(format!(
                    "kernel {v} is below the {MIN_KERNEL} minimum for eBPF collection"
                )),
                Some(v) if v < RECOMMENDED_KERNEL => warnings.push(format!(
                    "kernel {v} is below {RECOMMENDED_KERNEL}; eBPF collection is untested there"
                )),
                Some(_) => {}
            }
            if !probe.btf_present {
                blockers.push(format!(
                    "no kernel BTF at {BTF_PATH} (CONFIG_DEBUG_INFO_BTF disabled)"
                ));
            }
            if probe.lockdown == Lockdown::Confidentiality {
                blockers.push(
                    "kernel lockdown=confidentiality blocks kprobes and bpf_probe_read_kernel"
                        .to_string(),
                );
            }
            if !probe.has_bpf_caps() {
                let mut reason = "missing CAP_BPF/CAP_PERFMON".to_string();
                if probe.in_container {
                    reason.push_str(
                        " (running inside a container without the required capabilities)",
                    );
                }
                blockers.push(reason);
            }
            if !probe.ebpf_object_available {
                blockers.push(
                    "eBPF object not available (set UPLINK_EBPF_OBJECT or build with --cfg uplink_ebpf_embed)"
                        .to_string(),
                );
            }
        }

        let mut flow = Vec::new();
        if blockers.is_empty() {
            flow.push(FlowBackend::Ebpf);
        }
        flow.extend([FlowBackend::SockDiag, FlowBackend::ProcNet]);

        let mut dns = Vec::new();
        if probe.resolved_monitor_socket {
            dns.push(DnsBackend::ResolvedMonitor);
        }
        if probe.has_cap(CAP_NET_RAW) {
            dns.push(DnsBackend::RawCapture);
        }

        Self {
            flow,
            dns,
            ebpf_blockers: blockers,
            warnings,
        }
    }
}
