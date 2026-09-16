//! Spike 0-4 throwaway eBPF programs.
//!
//! Per-process/per-cgroup TCP+UDP byte accounting via a per-CPU hash map,
//! polled from userspace once per second (no per-packet ring-buffer events -
//! see `temp/research/spike-0-4-results.md` "design constraints").
//!
//! Program set (fentry primary, kprobe fallback for kernels/configs without
//! BTF fentry support - the userspace loader decides which to attach):
//!   - tcp_sendmsg        (tx bytes, TCP)
//!   - tcp_cleanup_rbuf   (rx bytes, TCP - called as the app drains the
//!     receive buffer, which is the standard aya/bcc-style approximation of
//!     "TCP application-layer rx bytes" without a ring buffer)
//!   - udp_sendmsg        (tx bytes, UDP)
//!   - udp_recvmsg        (rx bytes, UDP)
//!   - tracepoint sock:inet_sock_set_state (TCP_CLOSE lifecycle transition -
//!     logged for observability; see results doc for why full evict-by-key
//!     isn't wired up in this spike build)
//!
//! GPL-only helpers used here (recorded in the results doc): raw
//! `bpf_get_current_cgroup_id` (re-exported unwrapped by `aya_ebpf::helpers`)
//! and the tracepoint attach path both require a GPL-compatible license
//! string, hence `license = "MIT OR GPL-2.0-only"` in this crate's Cargo.toml
//! and the `"Dual MIT/GPL"` ELF license section below.

#![no_std]
#![no_main]

use aya_ebpf::{
    helpers::{bpf_get_current_cgroup_id, bpf_get_current_pid_tgid, bpf_probe_read_kernel},
    macros::{fentry, kprobe, map, tracepoint},
    maps::{PerCpuArray, PerCpuHashMap},
    programs::{FEntryContext, ProbeContext, TracePointContext},
};

/// Map key: (pid, cgroup_id, partial 5-tuple). IPv4-only for this spike (see
/// results doc "known limitations" - IPv6 would add `saddr_v6`/`daddr_v6`
/// [u8;16] fields and a family discriminant, same shape otherwise).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FlowKey {
    pub pid: u32,
    pub cgroup_id: u64,
    pub saddr: u32,
    pub daddr: u32,
    pub sport: u16,
    pub dport: u16,
    /// IPPROTO_TCP (6) or IPPROTO_UDP (17).
    pub proto: u8,
    pub _pad: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FlowCounters {
    pub tx_bytes: u64,
    pub rx_bytes: u64,
}

/// Per-CPU so hot-path updates never contend across cores; userspace sums
/// all CPU slots on each 1s poll (see `netspike/src/main.rs` `poll_map`).
#[map]
static FLOW_COUNTS: PerCpuHashMap<FlowKey, FlowCounters> =
    PerCpuHashMap::with_max_entries(10240, 0);

/// Single-slot counter of TCP_CLOSE transitions observed by the tracepoint
/// program below - lets the userspace loader show that the tracepoint is
/// actually firing without needing per-program `aya-log` output (see the
/// tracepoint program's doc comment for why `info!` was dropped from it).
#[map]
static TCP_CLOSE_EVENTS: PerCpuArray<u64> = PerCpuArray::with_max_entries(1, 0);

const IPPROTO_TCP: u8 = 6;
const IPPROTO_UDP: u8 = 17;
const TCP_CLOSE: u32 = 7;

#[inline(always)]
fn current_pid() -> u32 {
    (bpf_get_current_pid_tgid() >> 32) as u32
}

/// Reads `skc_daddr`/`skc_rcv_saddr` - the first two `u32` fields of
/// `struct sock_common` (offsets 0/4), which have been stable for well over
/// a decade - via raw `bpf_probe_read_kernel` rather than full
/// aya-tool-generated CO-RE bindings, to keep this spike's build simple.
/// Local/remote *port* extraction needs further-in fields
/// (`skc_num`/`skc_dport` or `inet_sport`) whose offset shifts by kernel
/// version/config, so it is intentionally left as a known limitation here
/// (see results doc) rather than hand-coding an offset that would silently
/// misread on a different kernel. Production should use
/// `aya-tool`-generated CO-RE bindings for `sock_common`/`inet_sock`
/// instead of hand offsets.
#[inline(always)]
unsafe fn read_daddr_saddr(sk: *const core::ffi::c_void) -> Option<(u32, u32)> {
    let daddr: u32 = unsafe { bpf_probe_read_kernel(sk as *const u32) }.ok()?;
    let saddr: u32 =
        unsafe { bpf_probe_read_kernel((sk as *const u8).add(4) as *const u32) }.ok()?;
    Some((daddr, saddr))
}

#[inline(always)]
fn account(sk: *const core::ffi::c_void, bytes: u64, proto: u8, is_tx: bool) {
    if bytes == 0 {
        return;
    }
    let (daddr, saddr) = match unsafe { read_daddr_saddr(sk) } {
        Some(v) => v,
        None => return,
    };
    let key = FlowKey {
        pid: current_pid(),
        cgroup_id: unsafe { bpf_get_current_cgroup_id() },
        saddr,
        daddr,
        // Port extraction intentionally omitted in this spike build (see
        // `read_daddr_saddr` doc comment) - all traffic for a (pid, cgroup,
        // ip pair) collapses into one key.
        sport: 0,
        dport: 0,
        proto,
        _pad: [0; 3],
    };
    let counters = match FLOW_COUNTS.get_ptr_mut(&key) {
        Some(c) => unsafe { &mut *c },
        None => {
            let zero = FlowCounters::default();
            let _ = FLOW_COUNTS.insert(&key, &zero, 0);
            match FLOW_COUNTS.get_ptr_mut(&key) {
                Some(c) => unsafe { &mut *c },
                None => return,
            }
        }
    };
    if is_tx {
        counters.tx_bytes = counters.tx_bytes.wrapping_add(bytes);
    } else {
        counters.rx_bytes = counters.rx_bytes.wrapping_add(bytes);
    }
}

// ---------------------------------------------------------------------
// fentry variants (preferred: lower overhead, no arg-register fragility;
// requires /sys/kernel/btf/vmlinux - see loader `attach_with_fallback`)
// ---------------------------------------------------------------------

#[fentry(function = "tcp_sendmsg")]
pub fn fentry_tcp_sendmsg(ctx: FEntryContext) -> u32 {
    let sk: *const core::ffi::c_void = ctx.arg(0);
    let size: usize = ctx.arg(2);
    account(sk, size as u64, IPPROTO_TCP, true);
    0
}

#[fentry(function = "tcp_cleanup_rbuf")]
pub fn fentry_tcp_cleanup_rbuf(ctx: FEntryContext) -> u32 {
    let sk: *const core::ffi::c_void = ctx.arg(0);
    let copied: i32 = ctx.arg(1);
    if copied > 0 {
        account(sk, copied as u64, IPPROTO_TCP, false);
    }
    0
}

#[fentry(function = "udp_sendmsg")]
pub fn fentry_udp_sendmsg(ctx: FEntryContext) -> u32 {
    let sk: *const core::ffi::c_void = ctx.arg(0);
    let size: usize = ctx.arg(2);
    account(sk, size as u64, IPPROTO_UDP, true);
    0
}

#[fentry(function = "udp_recvmsg")]
pub fn fentry_udp_recvmsg(ctx: FEntryContext) -> u32 {
    let sk: *const core::ffi::c_void = ctx.arg(0);
    let size: usize = ctx.arg(2);
    account(sk, size as u64, IPPROTO_UDP, false);
    0
}

// ---------------------------------------------------------------------
// kprobe fallbacks (attached instead of the fentry programs above when BTF
// fentry support is unavailable - the kernel function name is supplied at
// attach time on the userspace side, not baked into the macro)
// ---------------------------------------------------------------------

#[kprobe]
pub fn kprobe_tcp_sendmsg(ctx: ProbeContext) -> u32 {
    let sk: *const core::ffi::c_void = match ctx.arg(0) {
        Some(v) => v,
        None => return 0,
    };
    let size: usize = ctx.arg(2).unwrap_or(0);
    account(sk, size as u64, IPPROTO_TCP, true);
    0
}

#[kprobe]
pub fn kprobe_tcp_cleanup_rbuf(ctx: ProbeContext) -> u32 {
    let sk: *const core::ffi::c_void = match ctx.arg(0) {
        Some(v) => v,
        None => return 0,
    };
    let copied: i32 = ctx.arg(1).unwrap_or(0);
    if copied > 0 {
        account(sk, copied as u64, IPPROTO_TCP, false);
    }
    0
}

#[kprobe]
pub fn kprobe_udp_sendmsg(ctx: ProbeContext) -> u32 {
    let sk: *const core::ffi::c_void = match ctx.arg(0) {
        Some(v) => v,
        None => return 0,
    };
    let size: usize = ctx.arg(2).unwrap_or(0);
    account(sk, size as u64, IPPROTO_UDP, true);
    0
}

#[kprobe]
pub fn kprobe_udp_recvmsg(ctx: ProbeContext) -> u32 {
    let sk: *const core::ffi::c_void = match ctx.arg(0) {
        Some(v) => v,
        None => return 0,
    };
    let size: usize = ctx.arg(2).unwrap_or(0);
    account(sk, size as u64, IPPROTO_UDP, false);
    0
}

// ---------------------------------------------------------------------
// tracepoint: sock:inet_sock_set_state - TCP connect/close lifecycle
// ---------------------------------------------------------------------

/// Field offsets below were read from this spike's tested kernel via
/// `cat /sys/kernel/tracing/events/sock/inet_sock_set_state/format` inside
/// the build container and are NOT guaranteed stable across kernel
/// versions/configs - production should re-derive them per-target (the
/// format file is plain text and cheap to parse at build time) or use a
/// BTF raw tracepoint (`tp_btf`/`raw_tracepoint`) instead, which gets typed
/// struct access via CO-RE rather than manual offsets.
mod tp_offsets {
    pub const NEWSTATE: usize = 20;
    pub const SPORT: usize = 24;
    pub const DPORT: usize = 26;
    pub const SADDR: usize = 32;
    pub const DADDR: usize = 36;
}

#[tracepoint]
pub fn tp_inet_sock_set_state(ctx: TracePointContext) -> u32 {
    match try_inet_sock_set_state(ctx) {
        Ok(ret) => ret,
        Err(_) => 0,
    }
}

fn try_inet_sock_set_state(ctx: TracePointContext) -> Result<u32, i32> {
    let newstate: i32 = unsafe { ctx.read_at(tp_offsets::NEWSTATE)? };
    if newstate as u32 != TCP_CLOSE {
        return Ok(0);
    }
    let sport: u16 = unsafe { ctx.read_at(tp_offsets::SPORT)? };
    let dport: u16 = unsafe { ctx.read_at(tp_offsets::DPORT)? };
    let saddr: u32 = unsafe { ctx.read_at(tp_offsets::SADDR)? };
    let daddr: u32 = unsafe { ctx.read_at(tp_offsets::DADDR)? };
    // `FlowKey` doesn't track ports in this spike build (see `account`'s doc
    // comment), so exact evict-by-key isn't wired up here; this program
    // still demonstrates the connect/close lifecycle hook required by step
    // 3 of the plan. NOTE: an `aya_log` `info!` call was here originally but
    // triggered a verifier "fd N is not pointing to valid bpf_map" load
    // failure specific to this program when loaded as the 5th program
    // sharing the aya-log map after 4 fentry programs - see results doc
    // "known limitations"/troubleshooting notes. Counting the transition
    // itself (below) is unaffected.
    if let Some(counter) = TCP_CLOSE_EVENTS.get_ptr_mut(0) {
        unsafe { *counter += 1 };
    }
    let _ = (sport, dport, saddr, daddr);
    Ok(0)
}

#[cfg(not(test))]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    loop {}
}

#[no_mangle]
#[link_section = "license"]
pub static LICENSE: [u8; 13] = *b"Dual MIT/GPL\0";
