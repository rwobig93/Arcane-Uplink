//! aya loader glue for `crates/uplink-ebpf`: BTF offset injection, fentry /
//! fexit with per-hook kprobe fallback, BTF tracepoint lifecycle, and a 1s
//! poll of the shared LRU flow map on a dedicated thread.

pub mod btf;
pub mod maps;
pub mod object;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use aya::maps::{HashMap as BpfHashMap, MapData, PerCpuArray};
use aya::programs::{BtfTracePoint, FEntry, FExit, KProbe};
use aya::{Ebpf, EbpfLoader};
use tokio::sync::mpsc;
use uplink_core::identity::ProcessKey;
use uplink_proto::network::{CollectionMode, NetworkCapabilities};

use self::maps::{FlowTable, Offsets, PidNs, RawFlowKey, RawFlowValue};
use self::object::AlignedObject;
use super::identity::SharedResolver;
use super::procfs::ProcFs;
use super::{FailureStreak, SOURCE_POLL};
use crate::error::SourceError;
use crate::network::common::{FlowEvent, FlowSource};

pub const SOURCE_NAME: &str = "network.ebpf";
/// Unchanged keys are deleted after this many polls (LRU still bounds the
/// map if the loader falls behind).
const IDLE_POLLS: u32 = 30;
const DEFAULT_EPHEMERAL: (u16, u16) = (32_768, 60_999);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachMode {
    FEntry,
    FExit,
    KProbe,
    BtfTracePoint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tracing {
    Entry,
    Exit,
}

struct Hook {
    tracing: &'static str,
    kind: Tracing,
    kprobe: &'static str,
    kernel_fn: &'static str,
    required: bool,
}

const HOOKS: [Hook; 5] = [
    Hook {
        tracing: "fexit_tcp_sendmsg",
        kind: Tracing::Exit,
        kprobe: "kprobe_tcp_sendmsg",
        kernel_fn: "tcp_sendmsg",
        required: true,
    },
    Hook {
        tracing: "fentry_tcp_cleanup_rbuf",
        kind: Tracing::Entry,
        kprobe: "kprobe_tcp_cleanup_rbuf",
        kernel_fn: "tcp_cleanup_rbuf",
        required: true,
    },
    Hook {
        tracing: "fexit_udp_sendmsg",
        kind: Tracing::Exit,
        kprobe: "kprobe_udp_sendmsg",
        kernel_fn: "udp_sendmsg",
        required: false,
    },
    Hook {
        tracing: "fexit_udpv6_sendmsg",
        kind: Tracing::Exit,
        kprobe: "kprobe_udpv6_sendmsg",
        kernel_fn: "udpv6_sendmsg",
        required: false,
    },
    Hook {
        tracing: "fentry_skb_consume_udp",
        kind: Tracing::Entry,
        kprobe: "kprobe_skb_consume_udp",
        kernel_fn: "skb_consume_udp",
        required: false,
    },
];

/// Outcome of attaching one hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookReport {
    pub kernel_fn: &'static str,
    pub result: Result<AttachMode, String>,
}

/// Summary of attach outcomes for health: the optional hooks this kernel
/// could not attach, `None` when every hook is attached. A kprobe fallback
/// is a working mode with the same coverage, so it is not listed.
pub fn attach_summary(reports: &[HookReport]) -> Option<String> {
    let notes: Vec<String> = reports
        .iter()
        .filter_map(|r| match &r.result {
            Ok(_) => None,
            Err(err) => Some(format!("{} not attached ({err})", r.kernel_fn)),
        })
        .collect();
    (!notes.is_empty()).then(|| notes.join("; "))
}

/// The hooks running through their kprobe fallback, for the log.
fn kprobe_hooks(reports: &[HookReport]) -> Vec<&'static str> {
    reports
        .iter()
        .filter(|r| r.result == Ok(AttachMode::KProbe))
        .map(|r| r.kernel_fn)
        .collect()
}

#[derive(Default)]
struct State {
    events_lost: AtomicU64,
    reports: Mutex<Vec<HookReport>>,
}

pub struct EbpfFlowSource {
    object: Mutex<Option<AlignedObject>>,
    resolver: SharedResolver,
    proc: ProcFs,
    max_flows: u32,
    force_kprobe: bool,
    state: Arc<State>,
    stop: Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

impl EbpfFlowSource {
    pub fn new(object: AlignedObject, resolver: SharedResolver, proc: ProcFs) -> Self {
        Self {
            object: Mutex::new(Some(object)),
            resolver,
            proc,
            max_flows: 65_536,
            force_kprobe: std::env::var_os("UPLINK_EBPF_FORCE_KPROBE").is_some(),
            state: Arc::new(State::default()),
            stop: Mutex::new(None),
        }
    }

    pub fn reports(&self) -> Vec<HookReport> {
        self.state
            .reports
            .lock()
            .map(|r| r.clone())
            .unwrap_or_default()
    }
}

fn raise_memlock() {
    let rlim = libc::rlimit {
        rlim_cur: libc::RLIM_INFINITY,
        rlim_max: libc::RLIM_INFINITY,
    };
    // SAFETY: valid rlimit pointer. Failure is fine on memcg-accounted kernels.
    unsafe { libc::setrlimit(libc::RLIMIT_MEMLOCK, &rlim) };
}

fn attach_tracing(ebpf: &mut Ebpf, btf: &aya::Btf, hook: &Hook) -> Result<AttachMode, String> {
    let program = ebpf
        .program_mut(hook.tracing)
        .ok_or_else(|| format!("missing program {}", hook.tracing))?;
    match hook.kind {
        Tracing::Entry => {
            let p: &mut FEntry = program.try_into().map_err(|e| format!("{e}"))?;
            p.load(hook.kernel_fn, btf).map_err(|e| format!("{e}"))?;
            p.attach().map_err(|e| format!("{e}"))?;
            Ok(AttachMode::FEntry)
        }
        Tracing::Exit => {
            let p: &mut FExit = program.try_into().map_err(|e| format!("{e}"))?;
            p.load(hook.kernel_fn, btf).map_err(|e| format!("{e}"))?;
            p.attach().map_err(|e| format!("{e}"))?;
            Ok(AttachMode::FExit)
        }
    }
}

fn attach_kprobe(ebpf: &mut Ebpf, hook: &Hook) -> Result<AttachMode, String> {
    let p: &mut KProbe = ebpf
        .program_mut(hook.kprobe)
        .ok_or_else(|| format!("missing program {}", hook.kprobe))?
        .try_into()
        .map_err(|e| format!("{e}"))?;
    p.load().map_err(|e| format!("{e}"))?;
    p.attach(hook.kernel_fn, 0).map_err(|e| format!("{e}"))?;
    Ok(AttachMode::KProbe)
}

fn attach_lifecycle(ebpf: &mut Ebpf, btf: &aya::Btf) -> Result<AttachMode, String> {
    let p: &mut BtfTracePoint = ebpf
        .program_mut("tp_inet_sock_set_state")
        .ok_or("missing program tp_inet_sock_set_state")?
        .try_into()
        .map_err(|e| format!("{e}"))?;
    p.load("inet_sock_set_state", btf)
        .map_err(|e| format!("{e}"))?;
    p.attach().map_err(|e| format!("{e}"))?;
    Ok(AttachMode::BtfTracePoint)
}

struct Loaded {
    // Programs and links live as long as this value.
    _ebpf: Ebpf,
    flows: BpfHashMap<MapData, RawFlowKey, RawFlowValue>,
    stats: Option<PerCpuArray<MapData, u64>>,
    reports: Vec<HookReport>,
    /// Every non-`ns_local` tgid is still a valid `/proc` pid here.
    in_init_pidns: bool,
}

fn pid_namespace() -> Result<PidNs, String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata("/proc/self/ns/pid").map_err(|e| format!("pid namespace: {e}"))?;
    Ok(PidNs {
        dev: meta.dev(),
        ino: meta.ino(),
    })
}

fn load(object: &AlignedObject, max_flows: u32, force_kprobe: bool) -> Result<Loaded, String> {
    raise_memlock();
    let offsets: Offsets = btf::resolve_offsets(&btf::Btf::from_sys_fs()?)?;
    let pidns = pid_namespace()?;
    let kernel_btf = aya::Btf::from_sys_fs().map_err(|e| format!("aya BTF: {e}"))?;
    let mut ebpf = EbpfLoader::new()
        .btf(Some(&kernel_btf))
        .override_global("OFFSETS", &offsets, true)
        .override_global("PIDNS", &pidns, true)
        .map_max_entries("FLOWS", max_flows)
        .load(object.as_bytes())
        .map_err(|e| format!("loading eBPF object ({}): {e}", object.origin))?;

    let mut reports = Vec::new();
    for hook in &HOOKS {
        let mut result = if force_kprobe {
            Err("forced kprobe".to_string())
        } else {
            attach_tracing(&mut ebpf, &kernel_btf, hook)
        };
        if let Err(tracing_err) = &result {
            result = attach_kprobe(&mut ebpf, hook)
                .map_err(|kprobe_err| format!("{tracing_err}; kprobe: {kprobe_err}"));
        }
        if hook.required {
            if let Err(err) = &result {
                return Err(format!("attaching {}: {err}", hook.kernel_fn));
            }
        }
        reports.push(HookReport {
            kernel_fn: hook.kernel_fn,
            result,
        });
    }
    reports.push(HookReport {
        kernel_fn: "inet_sock_set_state",
        result: attach_lifecycle(&mut ebpf, &kernel_btf),
    });

    let flows = ebpf
        .take_map("FLOWS")
        .ok_or("missing FLOWS map")
        .and_then(|m| BpfHashMap::try_from(m).map_err(|_| "FLOWS map type mismatch"))?;
    let stats = ebpf
        .take_map("STATS")
        .and_then(|m| PerCpuArray::try_from(m).ok());
    Ok(Loaded {
        _ebpf: ebpf,
        flows,
        stats,
        reports,
        in_init_pidns: pidns.ino == maps::INIT_PID_NS_INO,
    })
}

fn poll_loop(
    mut loaded: Loaded,
    proc: ProcFs,
    resolver: SharedResolver,
    state: Arc<State>,
    events: mpsc::Sender<FlowEvent>,
    stop: std::sync::mpsc::Receiver<()>,
) {
    let ephemeral = proc
        .read("sys/net/ipv4/ip_local_port_range")
        .and_then(|c| maps::parse_port_range(&c))
        .unwrap_or(DEFAULT_EPHEMERAL);
    let mut table = FlowTable::default();
    // tgid -> (process, last poll seen): the final poll after a process
    // exits can no longer read /proc/<pid>/stat but must keep attributing
    // to the same (pid, starttime).
    let mut processes: HashMap<u32, (ProcessKey, u64)> = HashMap::new();
    let mut poll_no = 0u64;
    let mut failures = FailureStreak::default();
    loop {
        poll_no += 1;
        if poll_no.is_multiple_of(60) {
            processes.retain(|_, (_, seen)| poll_no - *seen < 60);
        }
        match stop.recv_timeout(SOURCE_POLL) {
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            _ => return,
        }
        let mut current: Vec<(RawFlowKey, RawFlowValue)> = Vec::new();
        let mut read_error = None;
        for entry in loaded.flows.iter() {
            match entry {
                Ok(entry) => current.push(entry),
                Err(error) => read_error = Some(error),
            }
        }
        // A read that yields nothing but errors must not be diffed: every
        // flow would look gone.
        if let Some(error) = read_error.filter(|_| current.is_empty()) {
            if failures.fail() {
                tracing::warn!(%error, "eBPF flow map source stopped");
                return;
            }
            continue;
        }
        failures.clear();
        let poll = table.diff(current, IDLE_POLLS);
        for key in &poll.remove {
            let _ = loaded.flows.remove(key);
        }
        let map_failures: u64 = loaded
            .stats
            .as_ref()
            .and_then(|s| s.get(&maps::STAT_FLOW_UPDATE_FAILED, 0).ok())
            .map(|v| v.iter().sum())
            .unwrap_or(0);
        state
            .events_lost
            .store(table.evicted + map_failures, Ordering::Relaxed);

        let now = super::now_unix_ms();
        let mut refreshed: HashMap<u32, ProcessKey> = HashMap::new();
        for delta in &poll.deltas {
            let tgid = delta.key.tgid;
            if tgid == 0 {
                continue;
            }
            if !(loaded.in_init_pidns || delta.key.ns_local == 1) {
                // Task outside our pid namespace: the tgid is not a /proc
                // pid here. Attribute by cgroup only (start time 0).
                let process = ProcessKey {
                    pid: tgid,
                    start_time_ticks: 0,
                };
                if let Ok(mut resolver) = resolver.lock() {
                    resolver.observe(process, Some(delta.key.cgroup_id));
                }
                for event in delta.to_events(process, ephemeral, now) {
                    if events.blocking_send(event).is_err() {
                        return;
                    }
                }
                continue;
            }
            let process = *refreshed.entry(tgid).or_insert_with(|| {
                let known = match (proc.process_key(tgid), processes.get(&tgid)) {
                    (Some(live), _) => live,
                    (None, Some((cached, _))) => *cached,
                    (None, None) => ProcessKey {
                        pid: tgid,
                        start_time_ticks: 0,
                    },
                };
                processes.insert(tgid, (known, poll_no));
                known
            });
            if let Ok(mut resolver) = resolver.lock() {
                resolver.observe(process, Some(delta.key.cgroup_id));
            }
            for event in delta.to_events(process, ephemeral, now) {
                if events.blocking_send(event).is_err() {
                    return;
                }
            }
        }
    }
}

#[async_trait]
impl FlowSource for EbpfFlowSource {
    fn name(&self) -> &str {
        SOURCE_NAME
    }

    fn capabilities(&self) -> NetworkCapabilities {
        NetworkCapabilities {
            mode: CollectionMode::Full,
            byte_counts_available: true,
            all_processes_visible: true,
            dns_names_available: false,
            service_attribution_available: true,
            events_lost: self.state.events_lost.load(Ordering::Relaxed),
            degraded_reason: attach_summary(&self.reports()),
            geoip: Default::default(),
        }
    }

    async fn start(&self, events: mpsc::Sender<FlowEvent>) -> Result<(), SourceError> {
        let object = self
            .object
            .lock()
            .map_err(|_| SourceError::Io("object lock poisoned".into()))?
            .take()
            .ok_or_else(|| SourceError::Unavailable("eBPF source already started".into()))?;
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let (proc, resolver, state) =
            (self.proc.clone(), self.resolver.clone(), self.state.clone());
        let (max_flows, force_kprobe) = (self.max_flows, self.force_kprobe);
        std::thread::Builder::new()
            .name(SOURCE_NAME.into())
            .spawn(move || match load(&object, max_flows, force_kprobe) {
                Ok(loaded) => {
                    let kprobes = kprobe_hooks(&loaded.reports);
                    if !kprobes.is_empty() {
                        tracing::info!(hooks = ?kprobes, "eBPF hooks attached via kprobe fallback");
                    }
                    if let Ok(mut reports) = state.reports.lock() {
                        *reports = loaded.reports.clone();
                    }
                    let _ = ready_tx.send(Ok(()));
                    poll_loop(loaded, proc, resolver, state, events, stop_rx);
                }
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                }
            })
            .map_err(SourceError::from)?;
        let ready = tokio::task::spawn_blocking(move || ready_rx.recv())
            .await
            .map_err(|e| SourceError::Io(e.to_string()))?
            .map_err(|_| SourceError::Io("eBPF loader thread exited".into()))?;
        ready.map_err(SourceError::Unavailable)?;
        *self
            .stop
            .lock()
            .map_err(|_| SourceError::Io("stop lock poisoned".into()))? = Some(stop_tx);
        Ok(())
    }

    async fn stop(&self) -> Result<(), SourceError> {
        if let Ok(mut stop) = self.stop.lock() {
            stop.take();
        }
        Ok(())
    }
}
