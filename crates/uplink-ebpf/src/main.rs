//! eBPF programs for per-process network byte attribution.
//!
//! Userspace (`uplink-collectors` `network::linux::ebpf`) polls and diffs
//! [`FLOWS`] once per second; there is no per-packet event stream.
//!
//! Hooks (fentry/fexit primary, kprobe fallback chosen per hook by the
//! loader):
//! - `tcp_sendmsg` (fexit: bytes actually queued; kprobe: requested size)
//! - `tcp_cleanup_rbuf` (bytes copied to the application)
//! - `udp_sendmsg` / `udpv6_sendmsg` (fexit: bytes sent; kprobe: requested)
//! - `skb_consume_udp` (bytes returned by `udp_recvmsg`/`udpv6_recvmsg`)
//! - BTF tracepoint `inet_sock_set_state` (connect/accept direction and
//!   close cleanup of [`SOCKS`])
//!
//! Field access: Rust eBPF has no compiler-emitted CO-RE relocations yet
//! (rust-lang/rfcs#3966), and `aya-tool` bindings bake in the build host's
//! offsets. Instead the loader resolves every kernel struct member offset
//! from the running kernel's `/sys/kernel/btf/vmlinux` and writes them into
//! [`OFFSETS`] (`.rodata`) before load, so the same object relocates to any
//! BTF-enabled kernel. Programs are inert until `OFFSETS.valid == 1`.
//!
//! No `aya-log`: the spike hit a verifier "fd is not pointing to valid
//! bpf_map" failure when a tracepoint shared the aya-log map; failures are
//! counted in [`STATS`] instead.
//!
//! GPL-only helper used: `bpf_get_current_cgroup_id` (and BTF tracepoints),
//! hence the `"Dual MIT/GPL"` license section.

#![no_std]
#![no_main]
// `core::intrinsics::atomic_xadd`, see `add`.
#![allow(internal_features)]
#![feature(core_intrinsics)]

use core::ffi::c_void;
use core::intrinsics::{atomic_xadd, AtomicOrdering};
use core::ptr::{addr_of_mut, read_volatile};

use aya_ebpf::bindings::bpf_pidns_info;
use aya_ebpf::helpers::{
    bpf_get_current_cgroup_id, bpf_get_current_pid_tgid, bpf_get_ns_current_pid_tgid,
    bpf_probe_read_kernel,
};
use aya_ebpf::macros::{btf_tracepoint, fentry, fexit, kprobe, map};
use aya_ebpf::maps::{LruHashMap, PerCpuArray};
use aya_ebpf::programs::{BtfTracePointContext, FEntryContext, FExitContext, ProbeContext};

// Layouts below are mirrored byte-for-byte by
// `uplink-collectors/src/network/linux/ebpf/maps.rs` (size-asserted there).

/// Flow map key: `(tgid, cgroup_id, 5-tuple)`. Ports are host byte order;
/// addresses are network byte order, IPv4 in the first 4 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FlowKey {
    /// Thread-group id in the loader's pid namespace when `ns_local == 1`,
    /// otherwise the init-namespace tgid.
    pub tgid: u32,
    /// `IPPROTO_TCP` (6) or `IPPROTO_UDP` (17).
    pub proto: u8,
    /// `AF_INET` (2) or `AF_INET6` (10).
    pub family: u8,
    /// [`DIR_UNKNOWN`], [`DIR_OUTBOUND`] or [`DIR_INBOUND`].
    pub direction: u8,
    /// 1 when `tgid` came from `bpf_get_ns_current_pid_tgid` for [`PIDNS`].
    pub ns_local: u8,
    pub cgroup_id: u64,
    pub local_addr: [u8; 16],
    pub remote_addr: [u8; 16],
    pub local_port: u16,
    pub remote_port: u16,
    pub _pad1: [u8; 4],
}

/// Cumulative counters shared by all CPUs; userspace diffs polls.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FlowValue {
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub tx_calls: u64,
    pub rx_calls: u64,
    pub connects: u64,
}

/// Per-socket lifecycle state keyed by `struct sock *`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SockInfo {
    pub direction: u8,
    /// 1 once the connection has been counted into a flow's `connects`.
    pub counted: u8,
    pub _pad: [u8; 6],
}

/// Kernel struct member byte offsets, resolved from BTF by the loader.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Offsets {
    pub valid: u32,
    pub has_ipv6: u32,
    pub skc_daddr: u32,
    pub skc_rcv_saddr: u32,
    pub skc_dport: u32,
    pub skc_num: u32,
    pub skc_family: u32,
    pub skc_v6_daddr: u32,
    pub skc_v6_rcv_saddr: u32,
    pub msghdr_msg_name: u32,
    pub skb_head: u32,
    pub skb_network_header: u32,
    pub skb_transport_header: u32,
}

#[no_mangle]
static OFFSETS: Offsets = Offsets {
    valid: 0,
    has_ipv6: 0,
    skc_daddr: 0,
    skc_rcv_saddr: 0,
    skc_dport: 0,
    skc_num: 0,
    skc_family: 0,
    skc_v6_daddr: 0,
    skc_v6_rcv_saddr: 0,
    msghdr_msg_name: 0,
    skb_head: 0,
    skb_network_header: 0,
    skb_transport_header: 0,
};

/// The loader's pid namespace (`stat /proc/self/ns/pid`), so tgids match
/// the loader's `/proc` even when it runs in a nested pid namespace
/// (containers, WSL distros).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PidNs {
    pub dev: u64,
    pub ino: u64,
}

#[no_mangle]
static PIDNS: PidNs = PidNs { dev: 0, ino: 0 };

pub const DIR_UNKNOWN: u8 = 0;
pub const DIR_OUTBOUND: u8 = 1;
pub const DIR_INBOUND: u8 = 2;

/// LRU: bounded under connection churn. One value per flow shared by all
/// CPUs (updated with atomic adds), so the preallocated memory does not
/// grow with the CPU count. Loader may resize via `map_max_entries`.
#[map]
static FLOWS: LruHashMap<FlowKey, FlowValue> = LruHashMap::with_max_entries(65_536, 0);

#[map]
static SOCKS: LruHashMap<u64, SockInfo> = LruHashMap::with_max_entries(65_536, 0);

/// Failure counters, see `STAT_*`.
#[map]
static STATS: PerCpuArray<u64> = PerCpuArray::with_max_entries(STAT_COUNT, 0);

pub const STAT_FLOW_UPDATE_FAILED: u32 = 0;
pub const STAT_READ_FAILED: u32 = 1;
pub const STAT_COUNT: u32 = 2;

const AF_INET: u16 = 2;
const AF_INET6: u16 = 10;
const IPPROTO_TCP: u8 = 6;
const IPPROTO_UDP: u8 = 17;
const TCP_ESTABLISHED: i32 = 1;
const TCP_SYN_SENT: i32 = 2;
const TCP_SYN_RECV: i32 = 3;
const TCP_CLOSE: i32 = 7;
const BPF_NOEXIST: u64 = 1;

#[inline(always)]
fn off(field: &u32) -> usize {
    unsafe { read_volatile(field) as usize }
}

#[inline(always)]
fn bump(stat: u32) {
    if let Some(slot) = STATS.get_ptr_mut(stat) {
        unsafe { *slot += 1 };
    }
}

#[inline(always)]
fn read_at<T>(base: *const c_void, offset: usize) -> Option<T> {
    if base.is_null() {
        return None;
    }
    unsafe { bpf_probe_read_kernel((base as *const u8).add(offset) as *const T) }.ok()
}

#[inline(always)]
fn widen_v4(a: [u8; 4]) -> [u8; 16] {
    [a[0], a[1], a[2], a[3], 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
}

#[inline(always)]
fn is_v4_mapped(a: &[u8; 16]) -> bool {
    a[0] == 0
        && a[1] == 0
        && a[2] == 0
        && a[3] == 0
        && a[4] == 0
        && a[5] == 0
        && a[6] == 0
        && a[7] == 0
        && a[8] == 0
        && a[9] == 0
        && a[10] == 0xff
        && a[11] == 0xff
}

/// Fills family/addresses/ports from `struct sock_common`.
#[inline(always)]
fn read_sock(sk: *const c_void, key: &mut FlowKey) -> Option<()> {
    let family: u16 = read_at(sk, off(&OFFSETS.skc_family))?;
    match family {
        AF_INET => {
            let remote: [u8; 4] = read_at(sk, off(&OFFSETS.skc_daddr))?;
            let local: [u8; 4] = read_at(sk, off(&OFFSETS.skc_rcv_saddr))?;
            key.remote_addr = widen_v4(remote);
            key.local_addr = widen_v4(local);
        }
        AF_INET6 => {
            if unsafe { read_volatile(&OFFSETS.has_ipv6) } == 0 {
                return None;
            }
            key.remote_addr = read_at(sk, off(&OFFSETS.skc_v6_daddr))?;
            key.local_addr = read_at(sk, off(&OFFSETS.skc_v6_rcv_saddr))?;
        }
        _ => return None,
    }
    key.family = family as u8;
    let dport: u16 = read_at(sk, off(&OFFSETS.skc_dport))?;
    key.remote_port = u16::from_be(dport);
    key.local_port = read_at(sk, off(&OFFSETS.skc_num))?;
    Some(())
}

/// Remote endpoint from a kernel-side `struct sockaddr` (unconnected
/// `sendto`). `sockaddr_in`/`sockaddr_in6` layouts are fixed UAPI.
#[inline(always)]
fn read_sockaddr(addr: *const c_void, key: &mut FlowKey) -> Option<()> {
    let family: u16 = read_at(addr, 0)?;
    let port: u16 = read_at(addr, 2)?;
    match family {
        AF_INET => {
            let a: [u8; 4] = read_at(addr, 4)?;
            key.remote_addr = widen_v4(a);
        }
        AF_INET6 => key.remote_addr = read_at(addr, 8)?,
        _ => return None,
    }
    key.remote_port = u16::from_be(port);
    Some(())
}

/// Remote endpoint from a received skb's IP/UDP headers (unconnected UDP).
#[inline(always)]
fn read_skb_source(skb: *const c_void, key: &mut FlowKey) -> Option<()> {
    let head: u64 = read_at(skb, off(&OFFSETS.skb_head))?;
    let network: u16 = read_at(skb, off(&OFFSETS.skb_network_header))?;
    let transport: u16 = read_at(skb, off(&OFFSETS.skb_transport_header))?;
    let head = head as *const c_void;
    let version: u8 = read_at(head, network as usize)?;
    match version >> 4 {
        4 => {
            let a: [u8; 4] = read_at(head, network as usize + 12)?;
            key.remote_addr = widen_v4(a);
        }
        6 => key.remote_addr = read_at(head, network as usize + 8)?,
        _ => return None,
    }
    let sport: u16 = read_at(head, transport as usize)?;
    key.remote_port = u16::from_be(sport);
    Some(())
}

/// `(tgid, ns_local)`: namespace-relative when the current task lives in
/// the loader's pid namespace, init-namespace tgid otherwise.
#[inline(always)]
fn current_tgid() -> (u32, u8) {
    let dev = unsafe { read_volatile(&PIDNS.dev) };
    let ino = unsafe { read_volatile(&PIDNS.ino) };
    if ino != 0 {
        let mut info = bpf_pidns_info { pid: 0, tgid: 0 };
        let ret = unsafe {
            bpf_get_ns_current_pid_tgid(
                dev,
                ino,
                &mut info,
                core::mem::size_of::<bpf_pidns_info>() as u32,
            )
        };
        if ret == 0 {
            return (info.tgid, 1);
        }
    }
    ((bpf_get_current_pid_tgid() >> 32) as u32, 0)
}

#[inline(always)]
fn new_key(proto: u8) -> FlowKey {
    let (tgid, ns_local) = current_tgid();
    FlowKey {
        tgid,
        proto,
        family: 0,
        direction: DIR_UNKNOWN,
        ns_local,
        cgroup_id: unsafe { bpf_get_current_cgroup_id() },
        local_addr: [0; 16],
        remote_addr: [0; 16],
        local_port: 0,
        remote_port: 0,
        _pad1: [0; 4],
    }
}

/// Direction and "first data on a newly observed connection" for a TCP
/// socket. Sockets that predate the loader get `DIR_UNKNOWN` and are never
/// counted as new connections.
#[inline(always)]
fn tcp_sock_state(sk: *const c_void) -> (u8, bool) {
    let id = sk as u64;
    match SOCKS.get_ptr_mut(&id) {
        Some(info) => {
            let info = unsafe { &mut *info };
            let first = info.counted == 0;
            if first {
                info.counted = 1;
            }
            (info.direction, first)
        }
        None => {
            let info = SockInfo {
                direction: DIR_UNKNOWN,
                counted: 1,
                _pad: [0; 6],
            };
            let _ = SOCKS.insert(&id, &info, 0);
            (DIR_UNKNOWN, false)
        }
    }
}

/// Atomic add whose result is unused. With `Relaxed` LLVM emits
/// `BPF_ATOMIC | BPF_ADD` without `BPF_FETCH` (the original `BPF_XADD`
/// encoding) that every supported kernel accepts; a fetching or seq_cst add
/// can become `atomic_fetch_add`, which needs 5.12+. The intrinsic is used
/// because `bpfel-unknown-none` does not expose `core::sync::atomic::AtomicU64`.
#[inline(always)]
fn add(counter: *mut u64, n: u64) {
    let _ = unsafe { atomic_xadd::<u64, u64, { AtomicOrdering::Relaxed }>(counter, n) };
}

#[inline(always)]
fn add_to(value: *mut FlowValue, bytes: u64, is_tx: bool, connect: bool) {
    unsafe {
        if is_tx {
            add(addr_of_mut!((*value).tx_bytes), bytes);
            add(addr_of_mut!((*value).tx_calls), 1);
        } else {
            add(addr_of_mut!((*value).rx_bytes), bytes);
            add(addr_of_mut!((*value).rx_calls), 1);
        }
        if connect {
            add(addr_of_mut!((*value).connects), 1);
        }
    }
}

/// Adds one update to the flow's shared counters. A new flow is inserted
/// already holding the update with `BPF_NOEXIST`, so a concurrent first
/// insert on another CPU is never overwritten: the loser gets `-EEXIST`
/// and retries as an atomic add to the winner's entry.
#[inline(always)]
fn account(key: &FlowKey, bytes: u64, is_tx: bool, connect: bool) {
    if let Some(value) = FLOWS.get_ptr_mut(key) {
        add_to(value, bytes, is_tx, connect);
        return;
    }
    let (tx, rx) = if is_tx { (bytes, 0) } else { (0, bytes) };
    let first = FlowValue {
        tx_bytes: tx,
        rx_bytes: rx,
        tx_calls: is_tx as u64,
        rx_calls: !is_tx as u64,
        connects: connect as u64,
    };
    if FLOWS.insert(key, &first, BPF_NOEXIST).is_ok() {
        return;
    }
    match FLOWS.get_ptr_mut(key) {
        Some(value) => add_to(value, bytes, is_tx, connect),
        // The winner's entry was evicted or removed before this lookup.
        None => {
            if FLOWS.insert(key, &first, BPF_NOEXIST).is_err() {
                bump(STAT_FLOW_UPDATE_FAILED);
            }
        }
    }
}

#[inline(always)]
fn enabled() -> bool {
    unsafe { read_volatile(&OFFSETS.valid) == 1 }
}

#[inline(always)]
fn on_tcp(sk: *const c_void, bytes: i64, is_tx: bool) {
    if bytes <= 0 || !enabled() {
        return;
    }
    let mut key = new_key(IPPROTO_TCP);
    if read_sock(sk, &mut key).is_none() {
        bump(STAT_READ_FAILED);
        return;
    }
    let (direction, first) = tcp_sock_state(sk);
    key.direction = direction;
    account(&key, bytes as u64, is_tx, first);
}

#[inline(always)]
fn on_udp_send(sk: *const c_void, msg: *const c_void, bytes: i64, v6_entry: bool) {
    if bytes <= 0 || !enabled() {
        return;
    }
    let mut key = new_key(IPPROTO_UDP);
    if read_sock(sk, &mut key).is_none() {
        bump(STAT_READ_FAILED);
        return;
    }
    if key.remote_port == 0 {
        // Unconnected socket: destination comes from sendto's msg_name.
        let name: u64 = match read_at(msg, off(&OFFSETS.msghdr_msg_name)) {
            Some(v) => v,
            None => return,
        };
        if read_sockaddr(name as *const c_void, &mut key).is_none() {
            bump(STAT_READ_FAILED);
            return;
        }
    }
    // udpv6_sendmsg hands v4-mapped destinations to udp_sendmsg, which is
    // hooked too: count those once, there.
    if v6_entry && is_v4_mapped(&key.remote_addr) {
        return;
    }
    account(&key, bytes as u64, true, false);
}

#[inline(always)]
fn on_udp_recv(sk: *const c_void, skb: *const c_void, bytes: i64) {
    if bytes <= 0 || !enabled() {
        return;
    }
    let mut key = new_key(IPPROTO_UDP);
    if read_sock(sk, &mut key).is_none() {
        bump(STAT_READ_FAILED);
        return;
    }
    if key.remote_port == 0 && read_skb_source(skb, &mut key).is_none() {
        bump(STAT_READ_FAILED);
        return;
    }
    account(&key, bytes as u64, false, false);
}

// ---- fentry / fexit (preferred) -------------------------------------------

/// `int tcp_sendmsg(struct sock *sk, struct msghdr *msg, size_t size)`;
/// arg 3 is the return value in fexit context (works before 5.17's
/// `bpf_get_func_ret`). The `int` return is not sign-extended in its 64-bit
/// slot, so it is read as `i32`: as `i64` an `-EAGAIN` reads as 2^32 - 11
/// bytes sent.
#[fexit(function = "tcp_sendmsg")]
pub fn fexit_tcp_sendmsg(ctx: FExitContext) -> u32 {
    let sk: *const c_void = ctx.arg(0);
    let ret: i32 = ctx.arg(3);
    on_tcp(sk, ret as i64, true);
    0
}

/// `void tcp_cleanup_rbuf(struct sock *sk, int copied)`.
#[fentry(function = "tcp_cleanup_rbuf")]
pub fn fentry_tcp_cleanup_rbuf(ctx: FEntryContext) -> u32 {
    let sk: *const c_void = ctx.arg(0);
    let copied: i32 = ctx.arg(1);
    on_tcp(sk, copied as i64, false);
    0
}

/// `int udp_sendmsg(struct sock *sk, struct msghdr *msg, size_t len)`.
#[fexit(function = "udp_sendmsg")]
pub fn fexit_udp_sendmsg(ctx: FExitContext) -> u32 {
    let sk: *const c_void = ctx.arg(0);
    let msg: *const c_void = ctx.arg(1);
    let ret: i32 = ctx.arg(3);
    on_udp_send(sk, msg, ret as i64, false);
    0
}

/// `int udpv6_sendmsg(struct sock *sk, struct msghdr *msg, size_t len)`.
#[fexit(function = "udpv6_sendmsg")]
pub fn fexit_udpv6_sendmsg(ctx: FExitContext) -> u32 {
    let sk: *const c_void = ctx.arg(0);
    let msg: *const c_void = ctx.arg(1);
    let ret: i32 = ctx.arg(3);
    on_udp_send(sk, msg, ret as i64, true);
    0
}

/// `void skb_consume_udp(struct sock *sk, struct sk_buff *skb, int len)`;
/// `len` is what `udp_recvmsg`/`udpv6_recvmsg` return (negative when
/// peeking).
#[fentry(function = "skb_consume_udp")]
pub fn fentry_skb_consume_udp(ctx: FEntryContext) -> u32 {
    let sk: *const c_void = ctx.arg(0);
    let skb: *const c_void = ctx.arg(1);
    let len: i32 = ctx.arg(2);
    on_udp_recv(sk, skb, len as i64);
    0
}

// ---- kprobe fallbacks (function name supplied at attach time) -------------
// Send-side kprobes see the requested size, not the bytes actually sent.

#[kprobe]
pub fn kprobe_tcp_sendmsg(ctx: ProbeContext) -> u32 {
    if let (Some(sk), Some(size)) = (ctx.arg::<*const c_void>(0), ctx.arg::<u64>(2)) {
        on_tcp(sk, size as i64, true);
    }
    0
}

#[kprobe]
pub fn kprobe_tcp_cleanup_rbuf(ctx: ProbeContext) -> u32 {
    if let (Some(sk), Some(copied)) = (ctx.arg::<*const c_void>(0), ctx.arg::<i32>(1)) {
        on_tcp(sk, copied as i64, false);
    }
    0
}

#[kprobe]
pub fn kprobe_udp_sendmsg(ctx: ProbeContext) -> u32 {
    if let (Some(sk), Some(msg), Some(size)) = (
        ctx.arg::<*const c_void>(0),
        ctx.arg::<*const c_void>(1),
        ctx.arg::<u64>(2),
    ) {
        on_udp_send(sk, msg, size as i64, false);
    }
    0
}

#[kprobe]
pub fn kprobe_udpv6_sendmsg(ctx: ProbeContext) -> u32 {
    if let (Some(sk), Some(msg), Some(size)) = (
        ctx.arg::<*const c_void>(0),
        ctx.arg::<*const c_void>(1),
        ctx.arg::<u64>(2),
    ) {
        on_udp_send(sk, msg, size as i64, true);
    }
    0
}

#[kprobe]
pub fn kprobe_skb_consume_udp(ctx: ProbeContext) -> u32 {
    if let (Some(sk), Some(skb), Some(len)) = (
        ctx.arg::<*const c_void>(0),
        ctx.arg::<*const c_void>(1),
        ctx.arg::<i32>(2),
    ) {
        on_udp_recv(sk, skb, len as i64);
    }
    0
}

// ---- lifecycle --------------------------------------------------------------

/// `trace_inet_sock_set_state(const struct sock *sk, int oldstate, int
/// newstate)`. Typed BTF tracepoint: no tracefs mount and no hardcoded
/// format-file offsets. `SYN_SENT` runs in the connecting task's context;
/// `SYN_RECV -> ESTABLISHED` usually runs in softirq, so only the socket
/// pointer (not the current task) is trusted here.
#[btf_tracepoint(function = "inet_sock_set_state")]
pub fn tp_inet_sock_set_state(ctx: BtfTracePointContext) -> u32 {
    let sk: *const c_void = ctx.arg(0);
    let oldstate: i32 = ctx.arg(1);
    let newstate: i32 = ctx.arg(2);
    let id = sk as u64;
    let direction = if newstate == TCP_SYN_SENT {
        DIR_OUTBOUND
    } else if oldstate == TCP_SYN_RECV && newstate == TCP_ESTABLISHED {
        DIR_INBOUND
    } else {
        if newstate == TCP_CLOSE {
            let _ = SOCKS.remove(&id);
        }
        return 0;
    };
    let info = SockInfo {
        direction,
        counted: 0,
        _pad: [0; 6],
    };
    let _ = SOCKS.insert(&id, &info, 0);
    0
}

#[cfg(not(test))]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    loop {}
}

#[no_mangle]
#[link_section = "license"]
pub static LICENSE: [u8; 13] = *b"Dual MIT/GPL\0";
