//! Spike 0-4 throwaway userspace loader.
//!
//! - Attaches the fentry programs from `netspike-ebpf`, falling back to the
//!   matching kprobe program per-hook if BTF/fentry isn't usable.
//! - Polls the per-CPU byte-count map once per second (no ring buffer),
//!   sums per-CPU values, diffs against the previous poll, and prints a
//!   per-second byte rate per flow key.
//! - Every second also runs the `sock_diag` fallback dump (see
//!   `sock_diag.rs`) and prints its totals alongside the eBPF totals for
//!   the same window, for the comparison table in the results doc.
//! - Resolves each observed `cgroup_id` to a cgroupfs path (see
//!   `cgroup.rs`) and reports whether it looks like a systemd unit, a
//!   container runtime cgroup, or neither.
//! - Checks systemd-resolved varlink monitor feasibility once at startup
//!   (see `dns.rs`).

mod bpf_stats;
mod cgroup;
mod dns;
mod sock_diag;

use std::collections::HashMap;
use std::os::fd::{AsFd, AsRawFd, RawFd};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use aya::maps::{PerCpuArray, PerCpuHashMap};
use aya::programs::{FEntry, KProbe, TracePoint};
use aya::{Btf, Ebpf};
use clap::Parser;
use log::{info, warn};

/// Mirrors `netspike-ebpf::FlowKey` byte-for-byte. Not shared via a common
/// crate in this spike (see `netspike-ebpf/Cargo.toml` doc comment) - kept
/// in sync manually, which is an acceptable shortcut for throwaway spike
/// code but would be a real risk in production (use a shared `-common`
/// crate there).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct FlowKey {
    pid: u32,
    cgroup_id: u64,
    saddr: u32,
    daddr: u32,
    sport: u16,
    dport: u16,
    proto: u8,
    _pad: [u8; 3],
}
unsafe impl aya::Pod for FlowKey {}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct FlowCounters {
    tx_bytes: u64,
    rx_bytes: u64,
}
unsafe impl aya::Pod for FlowCounters {}

#[derive(Parser, Debug)]
struct Opt {
    /// Path to the built `netspike-ebpf` ELF object.
    #[clap(
        long,
        default_value = "../netspike-ebpf/target/bpfel-unknown-none/release/netspike-ebpf"
    )]
    object: PathBuf,

    /// cgroupfs mount point to walk when resolving observed cgroup ids.
    #[clap(long, default_value = "/sys/fs/cgroup")]
    cgroup_root: PathBuf,

    /// How long to poll for before exiting (0 = run until Ctrl-C).
    #[clap(long, default_value_t = 60)]
    duration_secs: u64,

    /// Force kprobe attachment for every hook even when BTF/fentry is
    /// available, to compare overhead between the two attach modes.
    #[clap(long)]
    force_kprobe: bool,

    /// Skip the `kernel.bpf_stats_enabled` sysctl write (needed on kernels
    /// where it's already on, or when not running with CAP_SYS_ADMIN).
    #[clap(long)]
    no_bpf_stats: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttachMode {
    FEntry,
    KProbe,
}

impl std::fmt::Display for AttachMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AttachMode::FEntry => write!(f, "fentry"),
            AttachMode::KProbe => write!(f, "kprobe"),
        }
    }
}

fn try_attach_fentry(
    ebpf: &mut Ebpf,
    btf: &Btf,
    fentry_name: &str,
    kernel_fn: &str,
) -> Result<RawFd> {
    let prog: &mut FEntry = ebpf
        .program_mut(fentry_name)
        .with_context(|| format!("no program named {fentry_name}"))?
        .try_into()?;
    prog.load(kernel_fn, btf)?;
    prog.attach()?;
    Ok(prog.fd()?.as_fd().as_raw_fd())
}

fn attach_kprobe(ebpf: &mut Ebpf, kprobe_name: &str, kernel_fn: &str) -> Result<RawFd> {
    let prog: &mut KProbe = ebpf
        .program_mut(kprobe_name)
        .with_context(|| format!("no program named {kprobe_name}"))?
        .try_into()?;
    prog.load()?;
    prog.attach(kernel_fn, 0)?;
    Ok(prog.fd()?.as_fd().as_raw_fd())
}

/// Attaches one logical hook (e.g. "tcp_sendmsg"): tries the fentry program
/// first (when BTF is available and not overridden by `--force-kprobe`),
/// falling back to the kprobe program on any failure. This is the "fentry
/// primary, kprobe fallback" behavior required by the plan.
fn attach_hook(
    ebpf: &mut Ebpf,
    btf: Option<&Btf>,
    fentry_name: &str,
    kprobe_name: &str,
    kernel_fn: &str,
    force_kprobe: bool,
) -> Result<(AttachMode, RawFd)> {
    if !force_kprobe {
        if let Some(btf) = btf {
            match try_attach_fentry(ebpf, btf, fentry_name, kernel_fn) {
                Ok(fd) => return Ok((AttachMode::FEntry, fd)),
                Err(e) => warn!(
                    "fentry/{kernel_fn} unavailable ({e:#}), falling back to kprobe/{kernel_fn}"
                ),
            }
        }
    }
    let fd = attach_kprobe(ebpf, kprobe_name, kernel_fn)?;
    Ok((AttachMode::KProbe, fd))
}

#[tokio::main]
async fn main() -> Result<()> {
    env_logger::init();
    let opt = Opt::parse();

    // Needed on older kernels without memcg-based map accounting - see
    // aya-template's own comment on this (https://lwn.net/Articles/837122/).
    let rlim = libc::rlimit {
        rlim_cur: libc::RLIM_INFINITY,
        rlim_max: libc::RLIM_INFINITY,
    };
    if unsafe { libc::setrlimit(libc::RLIMIT_MEMLOCK, &rlim) } != 0 {
        warn!("failed to raise RLIMIT_MEMLOCK (may be fine on cgroup-memcg-accounted kernels)");
    }

    if !opt.no_bpf_stats {
        match bpf_stats::enable_bpf_stats() {
            Ok(()) => info!("kernel.bpf_stats_enabled=1 (per-program run_time_ns available)"),
            Err(e) => warn!("could not enable kernel.bpf_stats_enabled ({e:#}); eBPF-side CPU overhead numbers will be unavailable, only loader-side numbers will be reported"),
        }
    }

    let dns_feasibility = dns::check_varlink_resolve_monitor();
    info!("systemd-resolved varlink monitor feasibility: {dns_feasibility:?}");

    // Self-check: what does the kernel say *this* process's own cgroup path
    // is? Inside a plain container this is expected to be "0::/" (the
    // container's own cgroup namespace root, not the host-visible
    // `system.slice/docker-<id>.scope` path) - see results doc "container
    // case".
    let self_pid = std::process::id();
    match cgroup::read_proc_cgroup_path(self_pid, &opt.cgroup_root) {
        Some(path) => info!("self (pid {self_pid}) cgroup path per /proc/self/cgroup: {}", path.display()),
        None => warn!("could not read /proc/{self_pid}/cgroup"),
    }

    let btf = match Btf::from_sys_fs() {
        Ok(btf) => {
            info!("BTF available at /sys/kernel/btf/vmlinux - fentry attach will be attempted first");
            Some(btf)
        }
        Err(e) => {
            warn!("no BTF ({e:#}) - all hooks will use kprobe fallback");
            None
        }
    };

    let mut ebpf = Ebpf::load_file(&opt.object)
        .with_context(|| format!("loading eBPF object from {}", opt.object.display()))?;
    if let Err(e) = aya_log::EbpfLogger::init(&mut ebpf) {
        warn!("failed to initialize eBPF logger: {e}");
    }

    let hooks = [
        ("fentry_tcp_sendmsg", "kprobe_tcp_sendmsg", "tcp_sendmsg"),
        (
            "fentry_tcp_cleanup_rbuf",
            "kprobe_tcp_cleanup_rbuf",
            "tcp_cleanup_rbuf",
        ),
        ("fentry_udp_sendmsg", "kprobe_udp_sendmsg", "udp_sendmsg"),
        ("fentry_udp_recvmsg", "kprobe_udp_recvmsg", "udp_recvmsg"),
    ];

    let mut attached_fds = Vec::new();
    for (fentry_name, kprobe_name, kernel_fn) in hooks {
        let (mode, fd) = attach_hook(
            &mut ebpf,
            btf.as_ref(),
            fentry_name,
            kprobe_name,
            kernel_fn,
            opt.force_kprobe,
        )
        .with_context(|| format!("attaching hook for {kernel_fn}"))?;
        info!("attached {kernel_fn} via {mode}");
        attached_fds.push((kernel_fn, mode, fd));
    }

    {
        let program: &mut TracePoint = ebpf
            .program_mut("tp_inet_sock_set_state")
            .context("missing tp_inet_sock_set_state program")?
            .try_into()?;
        program.load()?;
        program.attach("sock", "inet_sock_set_state")?;
        info!("attached tracepoint sock:inet_sock_set_state");
    }

    let flow_map: PerCpuHashMap<_, FlowKey, FlowCounters> =
        PerCpuHashMap::try_from(ebpf.map("FLOW_COUNTS").context("missing FLOW_COUNTS map")?)?;
    let tcp_close_events: PerCpuArray<_, u64> = PerCpuArray::try_from(
        ebpf.map("TCP_CLOSE_EVENTS")
            .context("missing TCP_CLOSE_EVENTS map")?,
    )?;

    let start_cpu = bpf_stats::self_cpu_seconds().unwrap_or(0.0);
    let start_run_time_ns: HashMap<&str, u64> = attached_fds
        .iter()
        .filter_map(|(name, _, fd)| bpf_stats::run_time_ns(*fd).ok().map(|v| (*name, v)))
        .collect();

    let mut previous: HashMap<FlowKey, FlowCounters> = HashMap::new();
    let mut resolved_cgroups: HashMap<u64, cgroup::CgroupResolution> = HashMap::new();
    let start = tokio::time::Instant::now();
    let duration = if opt.duration_secs == 0 {
        None
    } else {
        Some(Duration::from_secs(opt.duration_secs))
    };
    let mut ticker = tokio::time::interval(Duration::from_secs(1));

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                info!("Ctrl-C received, exiting poll loop");
                break;
            }
            _ = ticker.tick() => {
                if let Some(d) = duration {
                    if start.elapsed() >= d {
                        break;
                    }
                }
                poll_once(&flow_map, &mut previous, &opt.cgroup_root, &mut resolved_cgroups);
                if let Ok(values) = tcp_close_events.get(&0, 0) {
                    let total: u64 = values.iter().sum();
                    if total > 0 {
                        info!("tracepoint sock:inet_sock_set_state TCP_CLOSE events observed so far: {total}");
                    }
                }
                match (sock_diag::dump_totals(netlink_packet_sock_diag::constants::IPPROTO_TCP),
                       sock_diag::dump_totals(netlink_packet_sock_diag::constants::IPPROTO_UDP)) {
                    (Ok(tcp), Ok(udp)) => info!(
                        "sock_diag totals: tcp sockets={} bytes_acked={} bytes_received={} | udp sockets={} bytes_acked={} bytes_received={}",
                        tcp.sockets, tcp.bytes_acked, tcp.bytes_received,
                        udp.sockets, udp.bytes_acked, udp.bytes_received,
                    ),
                    (tcp, udp) => warn!("sock_diag dump failed: tcp={tcp:?} udp={udp:?}"),
                }
            }
        }
    }

    let end_cpu = bpf_stats::self_cpu_seconds().unwrap_or(0.0);
    let wall = start.elapsed().as_secs_f64().max(1e-9);
    info!(
        "loader CPU overhead: {:.3}s over {:.1}s wall ({:.2}%)",
        end_cpu - start_cpu,
        wall,
        (end_cpu - start_cpu) / wall * 100.0
    );
    for (name, mode, fd) in &attached_fds {
        if let (Some(&start_ns), Ok(end_ns)) =
            (start_run_time_ns.get(name), bpf_stats::run_time_ns(*fd))
        {
            let delta_s = (end_ns - start_ns) as f64 / 1e9;
            info!(
                "eBPF prog {name} ({mode}): {:.6}s CPU over {:.1}s wall ({:.4}%)",
                delta_s,
                wall,
                delta_s / wall * 100.0
            );
        }
    }

    // `_flow_map` unused-drop warning guard: keep it alive until here.
    drop(flow_map);
    let _ = &ebpf; // keep programs/links attached until the process exits.

    Ok(())
}

fn poll_once<T: std::borrow::Borrow<aya::maps::MapData>>(
    flow_map: &PerCpuHashMap<T, FlowKey, FlowCounters>,
    previous: &mut HashMap<FlowKey, FlowCounters>,
    cgroup_root: &std::path::Path,
    resolved_cgroups: &mut HashMap<u64, cgroup::CgroupResolution>,
) {
    let mut current: HashMap<FlowKey, FlowCounters> = HashMap::new();
    for entry in flow_map.iter() {
        let (key, per_cpu_values) = match entry {
            Ok(v) => v,
            Err(e) => {
                warn!("map iteration error: {e}");
                continue;
            }
        };
        let mut summed = FlowCounters::default();
        for v in per_cpu_values.iter() {
            summed.tx_bytes += v.tx_bytes;
            summed.rx_bytes += v.rx_bytes;
        }
        current.insert(key, summed);
    }

    for (key, counters) in &current {
        let prev = previous.get(key).copied().unwrap_or_default();
        let tx_rate = counters.tx_bytes.saturating_sub(prev.tx_bytes);
        let rx_rate = counters.rx_bytes.saturating_sub(prev.rx_bytes);
        if tx_rate == 0 && rx_rate == 0 {
            continue;
        }
        let resolution = resolved_cgroups
            .entry(key.cgroup_id)
            .or_insert_with(|| {
                cgroup::resolve_cgroup_id(cgroup_root, key.cgroup_id).unwrap_or_else(|| {
                    warn!(
                        "cgroup_id={} (0x{:x}) did not resolve under {}",
                        key.cgroup_id,
                        key.cgroup_id,
                        cgroup_root.display()
                    );
                    cgroup::CgroupResolution {
                        path: std::path::PathBuf::from("<unresolved>"),
                        unit: None,
                        looks_containerized: false,
                    }
                })
            })
            .clone();
        info!(
            "pid={} cgroup_id={} proto={} cgroup={} (unit={:?} containerized={}) tx_bps={} rx_bps={}",
            key.pid,
            key.cgroup_id,
            key.proto,
            resolution.path.display(),
            resolution.unit,
            resolution.looks_containerized,
            tx_rate,
            rx_rate,
        );
    }

    *previous = current;
}
