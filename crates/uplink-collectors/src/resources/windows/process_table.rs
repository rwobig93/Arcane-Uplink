//! Per-process usage from one `NtQuerySystemInformation(SystemProcessInformation)`
//! call: CPU time, working set and I/O transfer counters for every process,
//! attributed to apps and services.
//!
//! The documented `SYSTEM_PROCESS_INFORMATION` hides `CreateTime`, `UserTime`,
//! `KernelTime` and the transfer counters in reserved arrays. Their offsets
//! below follow the phnt `ntexapi.h` layout; the reserved arrays' own offsets
//! are pinned against the `windows` crate definition at compile time and the
//! field offsets inside them by the `GetProcessTimes` / I/O growth tests.
//! `ReadTransferCount` / `WriteTransferCount` count file, network and device
//! transfers, so the scope is [`ProcessIoScope::AllIo`].

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sysinfo::Process;
use uplink_core::identity::{AppIdentity, ProcessKey};
use uplink_core::time::now_unix_ms;
use uplink_proto::resources::{ProcessIoScope, ProcessStats};
use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation};
use windows::Win32::Foundation::NTSTATUS;
use windows::Win32::System::WindowsProgramming::SYSTEM_PROCESS_INFORMATION;

use crate::error::SourceError;
use crate::network::windows::process::{ProcessInfoProvider, Win32ProcessInfo};
use crate::network::windows::services::ServiceMap;
use crate::resources::common::{AppKey, AppKind, ProcessUsageRow, ProcessUsageTick};

const STATUS_INFO_LENGTH_MISMATCH: NTSTATUS = NTSTATUS(0xC000_0004_u32 as i32);

/// Byte offsets inside one `SYSTEM_PROCESS_INFORMATION` entry (64-bit).
mod layout {
    pub const NEXT_ENTRY_OFFSET: usize = 0;
    pub const CREATE_TIME: usize = 32;
    pub const USER_TIME: usize = 40;
    pub const KERNEL_TIME: usize = 48;
    pub const IMAGE_NAME_LENGTH: usize = 56;
    pub const IMAGE_NAME_BUFFER: usize = 64;
    pub const PROCESS_ID: usize = 80;
    pub const WORKING_SET: usize = 144;
    pub const READ_TRANSFER: usize = 232;
    pub const WRITE_TRANSFER: usize = 240;
    /// Fixed part of an entry; thread records follow it.
    pub const FIXED_SIZE: usize = 256;
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::{offset_of, size_of};
    // Reserved1 holds WorkingSetPrivateSize, HardFaultCount, thread
    // high-watermark, CycleTime, CreateTime, UserTime and KernelTime.
    assert!(offset_of!(SYSTEM_PROCESS_INFORMATION, Reserved1) == 8);
    assert!(layout::CREATE_TIME == offset_of!(SYSTEM_PROCESS_INFORMATION, Reserved1) + 24);
    assert!(layout::KERNEL_TIME + 8 == offset_of!(SYSTEM_PROCESS_INFORMATION, Reserved1) + 48);
    assert!(layout::IMAGE_NAME_LENGTH == offset_of!(SYSTEM_PROCESS_INFORMATION, ImageName));
    assert!(layout::IMAGE_NAME_BUFFER == layout::IMAGE_NAME_LENGTH + 8);
    assert!(layout::PROCESS_ID == offset_of!(SYSTEM_PROCESS_INFORMATION, UniqueProcessId));
    assert!(layout::WORKING_SET == offset_of!(SYSTEM_PROCESS_INFORMATION, WorkingSetSize));
    // Reserved7 holds the three operation counts, then the three transfer counts.
    assert!(layout::READ_TRANSFER == offset_of!(SYSTEM_PROCESS_INFORMATION, Reserved7) + 24);
    assert!(layout::WRITE_TRANSFER == layout::READ_TRANSFER + 8);
    assert!(layout::FIXED_SIZE == size_of::<SYSTEM_PROCESS_INFORMATION>());
};

/// One process as the kernel reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawProcess {
    pub pid: u32,
    /// FILETIME ticks (100 ns since 1601).
    pub create_time: u64,
    /// User plus kernel time in 100 ns units.
    pub cpu_time_100ns: u64,
    pub working_set_bytes: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub image_name: String,
}

fn read_u16(buf: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(buf.get(at..at + 2)?.try_into().ok()?))
}

fn read_u32(buf: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(buf.get(at..at + 4)?.try_into().ok()?))
}

fn read_u64(buf: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(buf.get(at..at + 8)?.try_into().ok()?))
}

fn truncated() -> SourceError {
    SourceError::Parse("process information buffer is truncated".into())
}

/// Walks the entry chain of `buf`. `base` is the address `buf` starts at:
/// image-name pointers are absolute addresses inside the same buffer.
pub fn parse_process_buffer(buf: &[u8], base: usize) -> Result<Vec<RawProcess>, SourceError> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    loop {
        let entry = buf.get(offset..).ok_or_else(truncated)?;
        if entry.len() < layout::FIXED_SIZE {
            return Err(truncated());
        }
        let field = |at| read_u64(entry, at).ok_or_else(truncated);
        let name_len =
            usize::from(read_u16(entry, layout::IMAGE_NAME_LENGTH).ok_or_else(truncated)?);
        let name_ptr = field(layout::IMAGE_NAME_BUFFER)? as usize;
        let image_name = if name_len == 0 || name_ptr == 0 {
            String::new()
        } else {
            let start = name_ptr.checked_sub(base).ok_or_else(truncated)?;
            let bytes = buf
                .get(start..start.checked_add(name_len).ok_or_else(truncated)?)
                .ok_or_else(truncated)?;
            let units: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            String::from_utf16_lossy(&units)
        };
        out.push(RawProcess {
            pid: field(layout::PROCESS_ID)? as u32,
            create_time: field(layout::CREATE_TIME)?,
            cpu_time_100ns: field(layout::USER_TIME)?.saturating_add(field(layout::KERNEL_TIME)?),
            working_set_bytes: field(layout::WORKING_SET)?,
            read_bytes: field(layout::READ_TRANSFER)?,
            write_bytes: field(layout::WRITE_TRANSFER)?,
            image_name,
        });
        let next = read_u32(entry, layout::NEXT_ENTRY_OFFSET).ok_or_else(truncated)? as usize;
        if next == 0 {
            return Ok(out);
        }
        offset = offset.checked_add(next).ok_or_else(truncated)?;
    }
}

/// Reads the system process list into a reusable buffer.
pub struct SystemProcessTable {
    /// `u64` storage keeps the entries 8-byte aligned for the kernel.
    buffer: Vec<u64>,
}

impl SystemProcessTable {
    const INITIAL_BYTES: usize = 512 * 1024;
    const GROWTH_SLACK: usize = 64 * 1024;
    const MAX_ATTEMPTS: usize = 4;

    pub fn new() -> Self {
        Self {
            buffer: vec![0; Self::INITIAL_BYTES / 8],
        }
    }

    pub fn snapshot(&mut self) -> Result<Vec<RawProcess>, SourceError> {
        for _ in 0..Self::MAX_ATTEMPTS {
            let capacity = self.buffer.len() * 8;
            let mut needed = 0u32;
            // SAFETY: the buffer holds `capacity` writable bytes.
            let status = unsafe {
                NtQuerySystemInformation(
                    SystemProcessInformation,
                    self.buffer.as_mut_ptr().cast(),
                    capacity as u32,
                    &mut needed,
                )
            };
            if status.is_ok() {
                // SAFETY: the same allocation viewed as bytes.
                let bytes = unsafe {
                    std::slice::from_raw_parts(self.buffer.as_ptr().cast::<u8>(), capacity)
                };
                return parse_process_buffer(bytes, self.buffer.as_ptr() as usize);
            }
            if status != STATUS_INFO_LENGTH_MISMATCH {
                return Err(SourceError::Unavailable(format!(
                    "NtQuerySystemInformation failed (NTSTATUS {:#010x})",
                    status.0 as u32
                )));
            }
            // Processes can start between the size probe and the next call.
            let wanted = (needed as usize).max(capacity) + Self::GROWTH_SLACK;
            self.buffer = vec![0; wanted.div_ceil(8)];
        }
        Err(SourceError::Unavailable(
            "the process list kept growing while it was read".into(),
        ))
    }
}

impl Default for SystemProcessTable {
    fn default() -> Self {
        Self::new()
    }
}

/// [`ServiceMap`] that reloads on a slow cadence and when a service host
/// shows up that the map does not know.
struct ServiceCache {
    map: ServiceMap,
    loaded_at: Option<Instant>,
    loader: fn() -> Result<ServiceMap, SourceError>,
}

impl ServiceCache {
    const REFRESH: Duration = Duration::from_secs(60);
    /// Shortest gap between reloads forced by an unmapped service host.
    const MISS_RELOAD_GAP: Duration = Duration::from_secs(5);

    fn new(loader: fn() -> Result<ServiceMap, SourceError>) -> Self {
        Self {
            map: ServiceMap::default(),
            loaded_at: None,
            loader,
        }
    }

    fn reload(&mut self, now: Instant) {
        self.loaded_at = Some(now);
        match (self.loader)() {
            Ok(map) => self.map = map,
            Err(err) => {
                tracing::debug!(error = %err, "service list unavailable; keeping the last one")
            }
        }
    }

    /// `true` when the map changed.
    fn refresh_if_due(&mut self, now: Instant) -> bool {
        let due = self
            .loaded_at
            .is_none_or(|at| now.saturating_duration_since(at) >= Self::REFRESH);
        if due {
            self.reload(now);
        }
        due
    }

    /// `true` when the map was reloaded.
    fn reload_for_miss(&mut self, now: Instant) -> bool {
        let allowed = self
            .loaded_at
            .is_none_or(|at| now.saturating_duration_since(at) >= Self::MISS_RELOAD_GAP);
        if allowed {
            self.reload(now);
        }
        allowed
    }
}

/// Kernel-side entries that have no executable.
fn is_kernel_entry(pid: u32, image_name: &str) -> bool {
    pid == 4
        || ["Registry", "Memory Compression", "Secure System"]
            .iter()
            .any(|name| image_name.eq_ignore_ascii_case(name))
}

/// Maps processes to [`AppKey`]s. Image paths are looked up once per process;
/// the app key is recomputed whenever the service map reloads.
pub struct ProcessAttribution<P> {
    provider: P,
    images: HashMap<ProcessKey, Option<String>>,
    apps: HashMap<ProcessKey, Arc<AppKey>>,
    services: ServiceCache,
    kernel: Arc<AppKey>,
}

impl<P: ProcessInfoProvider> ProcessAttribution<P> {
    pub fn new(provider: P) -> Self {
        Self::with_service_loader(provider, ServiceMap::load)
    }

    fn with_service_loader(provider: P, loader: fn() -> Result<ServiceMap, SourceError>) -> Self {
        let kernel = Arc::new(AppKey {
            id: AppIdentity::derive_id("[system]", None, None),
            label: "System (kernel)".to_owned(),
            kind: AppKind::System,
            exe_path: None,
            service: None,
        });
        Self {
            provider,
            images: HashMap::new(),
            apps: HashMap::new(),
            services: ServiceCache::new(loader),
            kernel,
        }
    }

    pub fn services(&mut self, now: Instant) -> &ServiceMap {
        if self.services.refresh_if_due(now) {
            self.apps.clear();
        }
        &self.services.map
    }

    fn resolve(&mut self, process: &RawProcess, now: Instant) -> Arc<AppKey> {
        let key = ProcessKey {
            pid: process.pid,
            start_time_ticks: process.create_time,
        };
        if let Some(app) = self.apps.get(&key) {
            return Arc::clone(app);
        }
        if is_kernel_entry(process.pid, &process.image_name) {
            self.apps.insert(key, Arc::clone(&self.kernel));
            return Arc::clone(&self.kernel);
        }
        let mut service = self.services.map.identity_service(process.pid);
        if service.is_none()
            && process.image_name.eq_ignore_ascii_case("svchost.exe")
            && self.services.reload_for_miss(now)
        {
            self.apps.clear();
            service = self.services.map.identity_service(process.pid);
        }
        let provider = &self.provider;
        let image = self
            .images
            .entry(key)
            .or_insert_with(|| provider.image_path(process.pid))
            .clone();
        let app = Arc::new(Self::app_key(process, image, service));
        self.apps.insert(key, Arc::clone(&app));
        app
    }

    fn app_key(process: &RawProcess, image: Option<String>, service: Option<String>) -> AppKey {
        let name = if process.image_name.is_empty() {
            format!("pid {}", process.pid)
        } else {
            process.image_name.clone()
        };
        // An unreadable path still identifies the app by its image name.
        let identity_path = image.clone().unwrap_or_else(|| name.clone());
        match service {
            Some(service) => AppKey::derive(
                service.clone(),
                AppKind::Service,
                Some(identity_path),
                Some(service),
                None,
            ),
            None => {
                let label = image
                    .as_deref()
                    .and_then(|path| path.rsplit(['\\', '/']).next())
                    .filter(|file| !file.is_empty())
                    .map_or(name, str::to_owned);
                let mut key = AppKey::derive(label, AppKind::App, Some(identity_path), None, None);
                key.exe_path = image;
                key
            }
        }
    }

    /// Usage rows for one tick; PID 0 (idle time) is not usage. Forgets
    /// everything about processes that are gone.
    pub fn rows(&mut self, processes: Vec<RawProcess>, now: Instant) -> Vec<ProcessUsageRow> {
        self.services(now);
        let mut live = HashSet::with_capacity(processes.len());
        let mut rows = Vec::with_capacity(processes.len());
        for process in processes.iter().filter(|process| process.pid != 0) {
            let app = self.resolve(process, now);
            live.insert(ProcessKey {
                pid: process.pid,
                start_time_ticks: process.create_time,
            });
            rows.push(ProcessUsageRow {
                pid: process.pid,
                start_time_ticks: process.create_time,
                app,
                cpu_time_ns: process.cpu_time_100ns.saturating_mul(100),
                memory_bytes: process.working_set_bytes,
                io_read_bytes: Some(process.read_bytes),
                io_write_bytes: Some(process.write_bytes),
                gpu_pct: None,
                gpu_memory_bytes: None,
            });
        }
        self.images.retain(|key, _| live.contains(key));
        self.apps.retain(|key, _| live.contains(key));
        rows
    }
}

/// Everything the sampler needs for per-process usage and the live table's
/// service column.
pub struct ProcessUsageSource {
    table: SystemProcessTable,
    attribution: ProcessAttribution<Win32ProcessInfo>,
    clock: RefreshClock,
}

impl ProcessUsageSource {
    pub fn new() -> Self {
        Self {
            table: SystemProcessTable::new(),
            attribution: ProcessAttribution::new(Win32ProcessInfo),
            clock: RefreshClock::default(),
        }
    }

    pub fn tick(
        &mut self,
        logical_cpus: u32,
        memory_used_bytes: u64,
    ) -> Result<ProcessUsageTick, SourceError> {
        let processes = self.table.snapshot()?;
        Ok(ProcessUsageTick {
            ts_unix_ms: now_unix_ms(),
            logical_cpus,
            rows: self.attribution.rows(processes, Instant::now()),
            memory_used_bytes,
            io_scope: ProcessIoScope::AllIo,
            gpu: None,
        })
    }

    /// Records a sysinfo process refresh and returns the live-table context
    /// for the rows it produced.
    pub fn live_context(&mut self, logical_cpus: usize) -> LiveProcessContext<'_> {
        let now = Instant::now();
        let interval_secs = self.clock.mark(now);
        LiveProcessContext {
            interval_secs,
            logical_cpus: logical_cpus.max(1) as f64,
            services: self.attribution.services(now),
        }
    }
}

impl Default for ProcessUsageSource {
    fn default() -> Self {
        Self::new()
    }
}

/// Time between consecutive process refreshes, which sysinfo's per-refresh
/// I/O deltas span.
#[derive(Debug, Default)]
struct RefreshClock {
    last: Option<Instant>,
}

impl RefreshClock {
    /// Shorter gaps make byte deltas too coarse to be a rate.
    const MIN_INTERVAL: Duration = Duration::from_millis(200);

    /// Seconds since the previous mark; `None` for the first one, whose
    /// deltas are lifetime totals, and for gaps below [`Self::MIN_INTERVAL`].
    fn mark(&mut self, now: Instant) -> Option<f64> {
        let previous = self.last.replace(now)?;
        let gap = now.saturating_duration_since(previous);
        (gap >= Self::MIN_INTERVAL).then_some(gap.as_secs_f64())
    }
}

/// Fills the machine-share CPU, I/O rate and service fields of a live row.
pub struct LiveProcessContext<'a> {
    interval_secs: Option<f64>,
    logical_cpus: f64,
    services: &'a ServiceMap,
}

impl LiveProcessContext<'_> {
    pub fn apply(&self, process: &Process, stats: &mut ProcessStats) {
        stats.cpu_total_pct = Some((stats.cpu_pct / self.logical_cpus).clamp(0.0, 100.0));
        stats.service = self.services.identity_service(stats.pid);
        if let Some(secs) = self.interval_secs {
            let usage = process.disk_usage();
            stats.disk_read_bps = Some(usage.read_bytes as f64 / secs);
            stats.disk_write_bps = Some(usage.written_bytes as f64 / secs);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::windows::services::ServiceEntry;

    const BASE: usize = 0x1_0000;

    struct EntrySpec<'a> {
        pid: u32,
        create: u64,
        user: u64,
        kernel: u64,
        working_set: u64,
        read: u64,
        write: u64,
        name: &'a str,
    }

    /// Synthesises a chain of entries; names live after the last entry.
    fn build(specs: &[EntrySpec]) -> Vec<u8> {
        let stride = layout::FIXED_SIZE + 16;
        let names_start = stride * specs.len();
        let mut buf = vec![0u8; names_start];
        let mut name_at = names_start;
        for (i, spec) in specs.iter().enumerate() {
            let at = i * stride;
            let put = |buf: &mut Vec<u8>, field: usize, value: u64| {
                buf[at + field..at + field + 8].copy_from_slice(&value.to_le_bytes());
            };
            let next = if i + 1 == specs.len() {
                0
            } else {
                stride as u32
            };
            buf[at..at + 4].copy_from_slice(&next.to_le_bytes());
            put(&mut buf, layout::CREATE_TIME, spec.create);
            put(&mut buf, layout::USER_TIME, spec.user);
            put(&mut buf, layout::KERNEL_TIME, spec.kernel);
            put(&mut buf, layout::PROCESS_ID, u64::from(spec.pid));
            put(&mut buf, layout::WORKING_SET, spec.working_set);
            put(&mut buf, layout::READ_TRANSFER, spec.read);
            put(&mut buf, layout::WRITE_TRANSFER, spec.write);
            let units: Vec<u8> = spec
                .name
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect();
            buf[at + layout::IMAGE_NAME_LENGTH..at + layout::IMAGE_NAME_LENGTH + 2]
                .copy_from_slice(&(units.len() as u16).to_le_bytes());
            put(&mut buf, layout::IMAGE_NAME_BUFFER, (BASE + name_at) as u64);
            buf.extend_from_slice(&units);
            name_at += units.len();
        }
        buf
    }

    fn spec(pid: u32, name: &str) -> EntrySpec<'_> {
        EntrySpec {
            pid,
            create: 1000 + u64::from(pid),
            user: 30,
            kernel: 12,
            working_set: 4096 * u64::from(pid),
            read: 7,
            write: 9,
            name,
        }
    }

    #[test]
    fn parses_a_chain_with_reserved_field_offsets() {
        let buf = build(&[spec(4, "System"), spec(812, "svchost.exe")]);
        let rows = parse_process_buffer(&buf, BASE).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[1],
            RawProcess {
                pid: 812,
                create_time: 1812,
                cpu_time_100ns: 42,
                working_set_bytes: 4096 * 812,
                read_bytes: 7,
                write_bytes: 9,
                image_name: "svchost.exe".into(),
            }
        );
        assert_eq!(rows[0].image_name, "System");
    }

    #[test]
    fn a_zero_next_offset_ends_the_walk() {
        let mut buf = build(&[spec(1, "a.exe"), spec(2, "b.exe")]);
        buf[0..4].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(parse_process_buffer(&buf, BASE).unwrap().len(), 1);
    }

    #[test]
    fn a_truncated_buffer_is_an_error() {
        let buf = build(&[spec(1, "a.exe"), spec(2, "b.exe")]);
        assert!(parse_process_buffer(&buf[..layout::FIXED_SIZE - 1], BASE).is_err());
        assert!(parse_process_buffer(&buf[..layout::FIXED_SIZE + 20], BASE).is_err());
        // The second entry's name points past the end.
        let cut = buf.len() - 4;
        assert!(parse_process_buffer(&buf[..cut], BASE).is_err());
        assert!(parse_process_buffer(&[], BASE).is_err());
    }

    struct FakeImages(HashMap<u32, String>);

    impl ProcessInfoProvider for FakeImages {
        fn start_time_ticks(&self, _pid: u32) -> Option<u64> {
            None
        }

        fn image_path(&self, pid: u32) -> Option<String> {
            self.0.get(&pid).cloned()
        }
    }

    fn raw(pid: u32, name: &str) -> RawProcess {
        RawProcess {
            pid,
            create_time: 5000 + u64::from(pid),
            cpu_time_100ns: 10,
            working_set_bytes: 100,
            read_bytes: 1,
            write_bytes: 2,
            image_name: name.to_owned(),
        }
    }

    fn dns_loader() -> Result<ServiceMap, SourceError> {
        Ok(ServiceMap::from_entries([ServiceEntry {
            name: "Dnscache".into(),
            pid: 900,
        }]))
    }

    #[test]
    fn attribution_splits_services_systems_and_apps() {
        let svchost = r"C:\Windows\System32\svchost.exe".to_owned();
        let images = FakeImages(HashMap::from([
            (900, svchost.clone()),
            (901, svchost.clone()),
            (1200, r"C:\Tools\worker.exe".to_owned()),
        ]));
        let mut attribution = ProcessAttribution::with_service_loader(images, dns_loader);
        let rows = attribution.rows(
            vec![
                raw(0, "System Idle Process"),
                raw(4, "System"),
                raw(120, "Registry"),
                raw(900, "svchost.exe"),
                raw(901, "svchost.exe"),
                raw(1200, "worker.exe"),
                raw(1300, "protected.exe"),
            ],
            Instant::now(),
        );
        assert!(rows.iter().all(|row| row.pid != 0));
        let by_pid = |pid| rows.iter().find(|row| row.pid == pid).unwrap();
        assert_eq!(by_pid(4).app.kind, AppKind::System);
        assert_eq!(by_pid(120).app.id, by_pid(4).app.id);
        let dns = &by_pid(900).app;
        assert_eq!(dns.kind, AppKind::Service);
        assert_eq!(dns.label, "Dnscache");
        assert_eq!(dns.service.as_deref(), Some("Dnscache"));
        let bare = &by_pid(901).app;
        assert_eq!(bare.kind, AppKind::App);
        assert_ne!(bare.id, dns.id);
        assert_eq!(by_pid(1200).app.label, "worker.exe");
        let hidden = &by_pid(1300).app;
        assert_eq!(hidden.label, "protected.exe");
        assert_eq!(hidden.exe_path, None);
        assert_ne!(hidden.id, uplink_core::identity::UNKNOWN_PROCESS_ID);
        let usage = by_pid(1200);
        assert_eq!(usage.cpu_time_ns, 1000);
        assert_eq!(usage.io_read_bytes, Some(1));
    }

    #[test]
    fn service_map_reload_cadence() {
        let t0 = Instant::now();
        let mut cache = ServiceCache::new(dns_loader);
        assert!(cache.refresh_if_due(t0));
        assert!(!cache.refresh_if_due(t0 + Duration::from_secs(30)));
        assert!(!cache.reload_for_miss(t0 + Duration::from_secs(2)));
        assert!(cache.reload_for_miss(t0 + Duration::from_secs(6)));
        assert!(cache.refresh_if_due(t0 + Duration::from_secs(70)));
    }

    #[test]
    fn refresh_clock_skips_the_first_and_tiny_gaps() {
        let t0 = Instant::now();
        let mut clock = RefreshClock::default();
        assert_eq!(clock.mark(t0), None);
        assert_eq!(clock.mark(t0 + Duration::from_millis(50)), None);
        let secs = clock.mark(t0 + Duration::from_millis(2050)).unwrap();
        assert!((secs - 2.0).abs() < 1e-9);
    }

    fn own_times() -> (u64, u64) {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        let (mut create, mut exit, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        // SAFETY: pseudo-handle of this process and live out pointers.
        unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut create,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        }
        .unwrap();
        (ticks(create), ticks(kernel) + ticks(user))
    }

    fn own_row(table: &mut SystemProcessTable) -> RawProcess {
        let me = std::process::id();
        table
            .snapshot()
            .unwrap()
            .into_iter()
            .find(|process| process.pid == me)
            .expect("this process is listed")
    }

    #[test]
    fn live_buffer_matches_get_process_times() {
        // Burn some CPU so the time counters are non-zero.
        let mut acc = 0u64;
        for i in 0..200_000_000u64 {
            acc = acc.wrapping_add(i ^ (acc >> 3));
        }
        std::hint::black_box(acc);
        let (create, before) = own_times();
        let row = own_row(&mut SystemProcessTable::new());
        let (_, after) = own_times();
        assert_eq!(row.create_time, create);
        assert!(row.cpu_time_100ns > 0);
        assert!(
            row.cpu_time_100ns + 200_000 >= before && row.cpu_time_100ns <= after + 200_000,
            "{} not within {before}..{after}",
            row.cpu_time_100ns
        );
        assert!(row.working_set_bytes > 0);
        assert!(row.image_name.to_ascii_lowercase().contains("uplink"));
    }

    #[test]
    fn live_io_counters_grow_after_writing_a_file() {
        use std::io::Write;
        let mut table = SystemProcessTable::new();
        let before = own_row(&mut table);
        let path = std::env::temp_dir().join(format!("uplink-proc-io-{}.tmp", std::process::id()));
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(&vec![7u8; 4 << 20]).unwrap();
        file.sync_all().unwrap();
        drop(file);
        let after = own_row(&mut table);
        let _ = std::fs::remove_file(&path);
        assert!(
            after.write_bytes >= before.write_bytes + (4 << 20),
            "{} -> {}",
            before.write_bytes,
            after.write_bytes
        );
    }

    #[test]
    fn live_snapshot_has_no_idle_row_in_usage() {
        let mut source = ProcessUsageSource::new();
        let tick = source.tick(8, 1).unwrap();
        assert!(tick.rows.iter().all(|row| row.pid != 0));
        assert!(tick.rows.iter().any(|row| row.app.kind == AppKind::System));
        assert_eq!(tick.io_scope, ProcessIoScope::AllIo);
    }
}
