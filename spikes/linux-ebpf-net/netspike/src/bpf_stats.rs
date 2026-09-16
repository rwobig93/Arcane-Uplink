//! In-kernel eBPF program CPU-time accounting via `kernel.bpf_stats_enabled`
//! + `/proc/self/fdinfo/<fd>` `run_time_ns` (the standard technique also
//! used by `bpftool prog show`) - used to separate "eBPF program time" from
//! "userspace loader time" in the overhead numbers in the results doc.

use std::fs;
use std::os::fd::RawFd;

use anyhow::{Context, Result};

/// Requires `CAP_SYS_ADMIN` (present under `--privileged`, NOT present
/// under the production ambient capability set `CAP_BPF CAP_PERFMON
/// CAP_NET_RAW CAP_NET_ADMIN` - see results doc "known limitations": this
/// spike's overhead numbers for the eBPF side were only obtainable because
/// the container ran privileged, not with the daemon's eventual capability
/// set).
pub fn enable_bpf_stats() -> Result<()> {
    fs::write("/proc/sys/kernel/bpf_stats_enabled", b"1")
        .context("writing /proc/sys/kernel/bpf_stats_enabled=1 (needs CAP_SYS_ADMIN)")
}

/// Parses cumulative `run_time_ns` out of `/proc/self/fdinfo/<fd>` for a
/// loaded program fd. Only present while `bpf_stats_enabled=1`.
pub fn run_time_ns(fd: RawFd) -> Result<u64> {
    let contents = fs::read_to_string(format!("/proc/self/fdinfo/{fd}"))
        .with_context(|| format!("reading /proc/self/fdinfo/{fd}"))?;
    contents
        .lines()
        .find_map(|line| line.strip_prefix("run_time_ns:"))
        .and_then(|v| v.trim().parse::<u64>().ok())
        .with_context(|| {
            format!("no run_time_ns in fdinfo for fd {fd} (bpf_stats_enabled not set?)")
        })
}

/// Loader-side (userspace) CPU time consumed by this process so far, from
/// `/proc/self/stat` `utime`+`stime` (clock ticks -> seconds via
/// `sysconf(_SC_CLK_TCK)`, standard 100 Hz on every target here).
pub fn self_cpu_seconds() -> Result<f64> {
    let stat = fs::read_to_string("/proc/self/stat").context("reading /proc/self/stat")?;
    // Field 2 (comm) may contain spaces/parens, so split after the last ')'.
    let after_comm = stat
        .rsplit_once(')')
        .map(|(_, rest)| rest)
        .context("unexpected /proc/self/stat format")?;
    let fields: Vec<&str> = after_comm.split_whitespace().collect();
    // Fields after comm are numbered from 3 in `proc(5)`; utime is field 14,
    // stime is field 15, so index (14-3)=11 and (15-3)=12 here.
    let utime: u64 = fields
        .get(11)
        .context("missing utime field")?
        .parse()
        .context("parsing utime")?;
    let stime: u64 = fields
        .get(12)
        .context("missing stime field")?
        .parse()
        .context("parsing stime")?;
    let clk_tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    Ok((utime + stime) as f64 / clk_tck)
}
