//! Privileged path: one private real-time ferrisetw `UserTrace` session
//! (`ArcaneUplink-Net`) with `Microsoft-Windows-Kernel-Network`,
//! `Microsoft-Windows-DNS-Client` and `Microsoft-Windows-Kernel-Process`
//! (process keyword only), shared by [`EtwFlowSource`] and
//! [`EtwDnsObserver`]. The session starts when the first of them starts and
//! stops when both have stopped. Observation only: no WFP filters.
//!
//! - Stale sessions: [`EtwSession`] stops any session with the same name
//!   before starting (ferrisetw's `stop_if_exist` does the same again).
//! - Process capture: start/stop events fill [`ProcessLifecycle::global`],
//!   so processes that exit before attribution keep their image path. If the
//!   Kernel-Process provider cannot be enabled the session starts without it
//!   (logged once) and attribution falls back to `OpenProcess`.
//! - `EventsLost`: ferrisetw 1.2 has no accessor, so
//!   [`query_session_stats`] calls `ControlTraceW(EVENT_TRACE_CONTROL_QUERY)`
//!   by name.
//! - Hot path: the callback returns early for ignored event ids, decodes
//!   into a fixed-size [`FlowEvent`], folds byte events per flow key in a
//!   [`FlowCoalescer`] (flushed by age, count, a timer and on stop) and
//!   `try_send`s the result; drops are counted per raw observation.
//!   Payloads are read at fixed offsets once [`LayoutChecks`] has confirmed
//!   them against the schema parser for that event id. Until then, and for
//!   other event versions or short payloads, the much slower parser decides.
//!   A pid's start time comes from its recorded start event, else from a
//!   cache (one `OpenProcess` per new PID per revalidation window).
//!   Attribution, service names, signer and enrichment run later on the
//!   pump, never here.

use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ferrisetw::parser::Parser;
use ferrisetw::provider::{EventFilter, Provider, TraceFlags};
use ferrisetw::trace::{stop_trace_by_name, LoggingMode, TraceError, TraceProperties, UserTrace};
use ferrisetw::{EventRecord, SchemaLocator};
use tokio::sync::mpsc;
use uplink_core::build_identity::BuildIdentity;
use uplink_core::identity::ProcessKey;
use uplink_proto::network::{CollectionMode, NetworkCapabilities};
use windows::core::PCWSTR;
use windows::Win32::System::Diagnostics::Etw::{
    ControlTraceW, CONTROLTRACE_HANDLE, EVENT_TRACE_CONTROL_QUERY, EVENT_TRACE_PROPERTIES,
};

use super::super::common::{DnsObservation, DnsObserver, FlowCoalescer, FlowEvent, FlowSource};
use super::events::{
    classify, decode_dns, decode_kernel_network, decode_kernel_network_fixed,
    decode_kernel_process, filetime_to_unix_ms, ip_from_bytes, kernel_network_event_ids,
    to_flow_event, ConnectionDirections, EventProperties, KernelNetEvent, ProcessLifecycleEvent,
    DNS_CLIENT_PROVIDER, DNS_RESULT_EVENT_IDS, KERNEL_NETWORK_PROVIDER, KERNEL_PROCESS_KEYWORD,
    KERNEL_PROCESS_PROVIDER, PROCESS_START_EVENT_ID, PROCESS_STOP_EVENT_ID,
};
use super::layout_check::{CheckOutcome, LayoutChecks};
use super::lifecycle::ProcessLifecycle;
use super::payload::user_data;
use super::process::{ProcessKeyCache, Win32ProcessInfo};
use crate::error::SourceError;

/// This build's session name. Starting stops a session of the same name, so a
/// development build must not share the installed one.
pub const SESSION_NAME: &str = BuildIdentity::current().etw_session;

const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_WMI_INSTANCE_NOT_FOUND: u32 = 4201;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// ferrisetw parser adapter for [`EventProperties`].
struct ParserProps<'schema, 'record>(Parser<'schema, 'record>);

impl EventProperties for ParserProps<'_, '_> {
    fn raw(&self, name: &str) -> Option<Vec<u8>> {
        self.0.try_parse::<Vec<u8>>(name).ok()
    }

    fn u16(&self, name: &str) -> Option<u16> {
        self.0.try_parse::<u16>(name).ok()
    }

    fn u32(&self, name: &str) -> Option<u32> {
        self.0.try_parse::<u32>(name).ok()
    }

    fn u64(&self, name: &str) -> Option<u64> {
        self.0.try_parse::<u64>(name).ok()
    }

    /// ferrisetw only accepts properties typed `win:IPv4`/`win:IPv6`; any
    /// other template falls back to the raw bytes.
    fn ip_addr(&self, name: &str) -> Option<IpAddr> {
        self.0
            .try_parse::<IpAddr>(name)
            .ok()
            .or_else(|| ip_from_bytes(&self.raw(name)?))
    }

    fn string(&self, name: &str) -> Option<String> {
        self.0.try_parse::<String>(name).ok()
    }
}

/// In-process counters for the session (not ETW's own loss counters).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EtwCounters {
    pub net_events: u64,
    /// Network events that took the slow schema parser. A few per event id at
    /// the start of a session are normal; growth in step with `net_events`
    /// means the fixed offsets are not in use.
    pub net_parser_events: u64,
    pub dns_events: u64,
    /// Kernel-Process start/stop events.
    pub process_events: u64,
    pub decode_errors: u64,
    /// Events dropped because the flow/DNS queue was full.
    pub channel_dropped: u64,
}

/// ETW's own session statistics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionStats {
    pub events_lost: u32,
    pub real_time_buffers_lost: u32,
    pub log_buffers_lost: u32,
    pub buffers_written: u32,
}

struct Decoder {
    directions: ConnectionDirections,
    processes: ProcessKeyCache<Win32ProcessInfo>,
}

struct Shared {
    flows: Mutex<Option<mpsc::Sender<FlowEvent>>>,
    /// Always locked after `flows`.
    coalescer: Mutex<FlowCoalescer>,
    dns: Mutex<Option<mpsc::Sender<DnsObservation>>>,
    dns_attached: AtomicBool,
    decoder: Mutex<Decoder>,
    lifecycle: &'static ProcessLifecycle,
    /// Whether the running session includes the Kernel-Process provider.
    process_capture: AtomicBool,
    process_capture_warned: AtomicBool,
    net_events: AtomicU64,
    net_parser_events: AtomicU64,
    dns_events: AtomicU64,
    process_events: AtomicU64,
    decode_errors: AtomicU64,
    channel_dropped: AtomicU64,
}

impl Shared {
    fn on_kernel_process(&self, record: &EventRecord, locator: &SchemaLocator) {
        let event_id = record.event_id();
        if event_id != PROCESS_START_EVENT_ID && event_id != PROCESS_STOP_EVENT_ID {
            return;
        }
        self.process_events.fetch_add(1, Ordering::Relaxed);
        let Ok(schema) = locator.event_schema(record) else {
            self.decode_errors.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let props = ParserProps(Parser::create(record, &schema));
        let now = Instant::now();
        match decode_kernel_process(event_id, &props) {
            Ok(Some(ProcessLifecycleEvent::Start {
                key,
                parent_pid,
                image_name,
            })) => self.lifecycle.on_start(key, parent_pid, &image_name, now),
            Ok(Some(ProcessLifecycleEvent::Stop { key })) => self.lifecycle.on_stop(key, now),
            Ok(None) => {}
            Err(_) => {
                self.decode_errors.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn on_kernel_network(
        &self,
        record: &EventRecord,
        locator: &SchemaLocator,
        layouts: &LayoutChecks,
    ) {
        if classify(record.event_id()).is_none() {
            return;
        }
        let flows = lock(&self.flows);
        let Some(sender) = flows.as_ref() else {
            return;
        };
        self.net_events.fetch_add(1, Ordering::Relaxed);
        let Some(decoded) = self.decode_network(record, locator, layouts) else {
            return;
        };
        let ts_unix_ms = filetime_to_unix_ms(record.raw_timestamp());
        let now = Instant::now();
        let event = {
            let mut decoder = lock(&self.decoder);
            let direction = decoder.directions.observe(&decoded);
            // A recorded start event names the process even after it exits;
            // `OpenProcess` covers processes started before the session.
            let process = match self.lifecycle.current_start(decoded.pid, now) {
                Some(start_time_ticks) => ProcessKey {
                    pid: decoded.pid,
                    start_time_ticks,
                },
                None => decoder.processes.resolve(decoded.pid, now),
            };
            to_flow_event(&decoded, process, direction, ts_unix_ms)
        };
        if let Some(event) = event {
            lock(&self.coalescer).push(event, now, |out| self.send_flow(sender, out));
        }
    }

    /// Decodes a kept Kernel-Network event; `None` when it resolves to PID 0 or
    /// cannot be decoded (counted).
    fn decode_network(
        &self,
        record: &EventRecord,
        locator: &SchemaLocator,
        layouts: &LayoutChecks,
    ) -> Option<KernelNetEvent> {
        let event_id = record.event_id();
        let version = record.version();
        let header_pid = record.process_id();
        let payload = user_data(record);
        if layouts.is_confirmed(event_id) {
            if let Ok(decoded) = decode_kernel_network_fixed(event_id, version, header_pid, payload)
            {
                return decoded;
            }
        }
        self.net_parser_events.fetch_add(1, Ordering::Relaxed);
        let Ok(schema) = locator.event_schema(record) else {
            self.decode_errors.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        let props = ParserProps(Parser::create(record, &schema));
        let parsed = decode_kernel_network(event_id, header_pid, &props);
        let outcome = layouts.check(event_id, version, header_pid, payload, &parsed, || {
            decode_kernel_network(event_id, 0, &props)
        });
        if outcome == CheckOutcome::Rejected {
            tracing::warn!(
                event_id,
                payload_len = payload.len(),
                "network event layout differs from the expected one; using the slower parser for this event id"
            );
        }
        parsed.unwrap_or_else(|_| {
            self.decode_errors.fetch_add(1, Ordering::Relaxed);
            None
        })
    }

    /// Drops are counted per raw observation so health stays truthful when a
    /// coalesced event is lost.
    fn send_flow(&self, sender: &mpsc::Sender<FlowEvent>, event: FlowEvent) {
        if sender.try_send(event).is_err() {
            self.channel_dropped
                .fetch_add(event.activity.observations(), Ordering::Relaxed);
        }
    }

    /// Sends coalesced events that have waited long enough, or all of them
    /// with `force`.
    fn flush_flows(&self, force: bool) {
        let flows = lock(&self.flows);
        let Some(sender) = flows.as_ref() else {
            return;
        };
        let mut coalescer = lock(&self.coalescer);
        if force {
            coalescer.flush(|out| self.send_flow(sender, out));
        } else {
            coalescer.flush_due(Instant::now(), |out| self.send_flow(sender, out));
        }
    }

    fn on_dns_client(&self, record: &EventRecord, locator: &SchemaLocator) {
        let event_id = record.event_id();
        if !DNS_RESULT_EVENT_IDS.contains(&event_id) {
            return;
        }
        let dns = lock(&self.dns);
        let Some(sender) = dns.as_ref() else {
            return;
        };
        self.dns_events.fetch_add(1, Ordering::Relaxed);
        let Ok(schema) = locator.event_schema(record) else {
            self.decode_errors.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let props = ParserProps(Parser::create(record, &schema));
        let ts_unix_ms = filetime_to_unix_ms(record.raw_timestamp());
        if let Some(observation) = decode_dns(event_id, record.process_id(), ts_unix_ms, &props) {
            if sender.try_send(observation).is_err() {
                self.channel_dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// Owner of the shared real-time session.
pub struct EtwSession {
    name: String,
    shared: Arc<Shared>,
    trace: Mutex<Option<UserTrace>>,
    events_lost: AtomicU64,
}

impl EtwSession {
    pub fn new(name: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            name: name.into(),
            shared: Arc::new(Shared {
                flows: Mutex::new(None),
                coalescer: Mutex::new(FlowCoalescer::default()),
                dns: Mutex::new(None),
                dns_attached: AtomicBool::new(false),
                decoder: Mutex::new(Decoder {
                    directions: ConnectionDirections::default(),
                    processes: ProcessKeyCache::new(
                        Win32ProcessInfo,
                        ProcessKeyCache::<Win32ProcessInfo>::DEFAULT_REVALIDATE,
                    ),
                }),
                lifecycle: ProcessLifecycle::global(),
                process_capture: AtomicBool::new(false),
                process_capture_warned: AtomicBool::new(false),
                net_events: AtomicU64::new(0),
                net_parser_events: AtomicU64::new(0),
                dns_events: AtomicU64::new(0),
                process_events: AtomicU64::new(0),
                decode_errors: AtomicU64::new(0),
                channel_dropped: AtomicU64::new(0),
            }),
            trace: Mutex::new(None),
            events_lost: AtomicU64::new(0),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn is_running(&self) -> bool {
        lock(&self.trace).is_some()
    }

    pub fn dns_attached(&self) -> bool {
        self.shared.dns_attached.load(Ordering::Relaxed)
    }

    /// `true` while the session records process start/stop events.
    pub fn process_capture(&self) -> bool {
        self.is_running() && self.shared.process_capture.load(Ordering::Relaxed)
    }

    /// Last `EventsLost` read by [`Self::refresh_stats`].
    pub fn events_lost(&self) -> u64 {
        self.events_lost.load(Ordering::Relaxed)
    }

    pub fn counters(&self) -> EtwCounters {
        EtwCounters {
            net_events: self.shared.net_events.load(Ordering::Relaxed),
            net_parser_events: self.shared.net_parser_events.load(Ordering::Relaxed),
            dns_events: self.shared.dns_events.load(Ordering::Relaxed),
            process_events: self.shared.process_events.load(Ordering::Relaxed),
            decode_errors: self.shared.decode_errors.load(Ordering::Relaxed),
            channel_dropped: self.shared.channel_dropped.load(Ordering::Relaxed),
        }
    }

    /// Queries ETW's statistics for this session and caches `EventsLost`.
    pub fn refresh_stats(&self) -> Result<SessionStats, SourceError> {
        let stats = query_session_stats(&self.name)?;
        self.events_lost
            .store(u64::from(stats.events_lost), Ordering::Relaxed);
        Ok(stats)
    }

    /// Stops a leftover session with this name (crash/restart), then starts
    /// the providers. Blocking; call from a blocking thread.
    pub fn ensure_started(&self) -> Result<(), SourceError> {
        let mut trace = lock(&self.trace);
        if trace.is_some() {
            return Ok(());
        }
        // "Not found" and unelevated "access denied" both surface properly
        // from the start call below, so the result is ignored here.
        let _ = stop_trace_by_name(&self.name);

        let (started, process_capture) = match self.start_trace(true) {
            Ok(started) => (started, true),
            Err(process_err) => {
                // A failed provider enable leaves the half-started session
                // behind; clear it before retrying without Kernel-Process.
                let _ = stop_trace_by_name(&self.name);
                let started = self.start_trace(false).map_err(map_trace_error)?;
                if !self
                    .shared
                    .process_capture_warned
                    .swap(true, Ordering::Relaxed)
                {
                    tracing::warn!(
                        error = ?process_err,
                        "ETW process events unavailable; processes that exit quickly may show as unknown"
                    );
                }
                (started, false)
            }
        };
        self.shared
            .process_capture
            .store(process_capture, Ordering::Relaxed);
        self.events_lost.store(0, Ordering::Relaxed);
        *trace = Some(started);
        Ok(())
    }

    fn start_trace(&self, with_process: bool) -> Result<UserTrace, TraceError> {
        let net = Arc::clone(&self.shared);
        // Owned by this trace's callback: every session checks afresh, and a
        // callback still running when its session stops cannot touch the next
        // one's state.
        let layouts = LayoutChecks::new();
        let net_provider = Provider::by_guid(KERNEL_NETWORK_PROVIDER)
            .add_filter(EventFilter::ByEventIds(kernel_network_event_ids()))
            .add_callback(move |record: &EventRecord, locator: &SchemaLocator| {
                net.on_kernel_network(record, locator, &layouts)
            })
            .build();
        let dns = Arc::clone(&self.shared);
        let dns_provider = Provider::by_guid(DNS_CLIENT_PROVIDER)
            .add_callback(move |record: &EventRecord, locator: &SchemaLocator| {
                dns.on_dns_client(record, locator)
            })
            .trace_flags(TraceFlags::EVENT_ENABLE_PROPERTY_PROCESS_START_KEY)
            .build();
        let mut builder = UserTrace::new()
            .named(self.name.clone())
            .set_trace_properties(session_properties())
            .enable(net_provider)
            .enable(dns_provider);
        if with_process {
            let process = Arc::clone(&self.shared);
            builder = builder.enable(
                Provider::by_guid(KERNEL_PROCESS_PROVIDER)
                    .any(KERNEL_PROCESS_KEYWORD)
                    .add_callback(move |record: &EventRecord, locator: &SchemaLocator| {
                        process.on_kernel_process(record, locator)
                    })
                    .build(),
            );
        }
        builder.start_and_process()
    }

    /// Stops the session once neither sink is attached. Blocking.
    pub fn release_if_idle(&self) -> Result<(), SourceError> {
        let mut trace = lock(&self.trace);
        if lock(&self.shared.flows).is_some() || lock(&self.shared.dns).is_some() {
            return Ok(());
        }
        if let Some(running) = trace.take() {
            let counters = self.counters();
            tracing::debug!(
                net_events = counters.net_events,
                net_parser_events = counters.net_parser_events,
                decode_errors = counters.decode_errors,
                "stopping the network ETW session"
            );
            running.stop().map_err(map_trace_error)?;
        }
        Ok(())
    }

    async fn attach_flows(
        self: &Arc<Self>,
        sender: mpsc::Sender<FlowEvent>,
    ) -> Result<(), SourceError> {
        *lock(&self.shared.flows) = Some(sender);
        let result = self.start_blocking().await;
        if result.is_err() {
            *lock(&self.shared.flows) = None;
        }
        result
    }

    async fn attach_dns(
        self: &Arc<Self>,
        sender: mpsc::Sender<DnsObservation>,
    ) -> Result<(), SourceError> {
        *lock(&self.shared.dns) = Some(sender);
        let result = self.start_blocking().await;
        self.shared
            .dns_attached
            .store(result.is_ok(), Ordering::Relaxed);
        if result.is_err() {
            *lock(&self.shared.dns) = None;
        }
        result
    }

    async fn start_blocking(self: &Arc<Self>) -> Result<(), SourceError> {
        let session = Arc::clone(self);
        tokio::task::spawn_blocking(move || session.ensure_started())
            .await
            .map_err(|err| SourceError::Io(format!("ETW start task: {err}")))?
    }

    async fn release_blocking(self: &Arc<Self>) -> Result<(), SourceError> {
        let session = Arc::clone(self);
        tokio::task::spawn_blocking(move || session.release_if_idle())
            .await
            .map_err(|err| SourceError::Io(format!("ETW stop task: {err}")))?
    }
}

/// Session buffer size in KB.
const SESSION_BUFFER_KB: u32 = 64;
/// Floor for the buffer pool; the pool grows with the processor count.
const SESSION_MIN_BUFFER_POOL: u32 = 64;

/// Per-processor 64 KB buffers with a pool that scales with the core count,
/// so bursts neither contend on one buffer nor overflow it.
fn session_properties() -> TraceProperties {
    let cpus = std::thread::available_parallelism()
        .map(|count| u32::try_from(count.get()).unwrap_or(u32::MAX))
        .unwrap_or(1);
    TraceProperties {
        buffer_size: SESSION_BUFFER_KB,
        max_buffer: SESSION_MIN_BUFFER_POOL.max(cpus.saturating_mul(8)),
        log_file_mode: LoggingMode::EVENT_TRACE_REAL_TIME_MODE,
        ..TraceProperties::default()
    }
}

fn map_trace_error(err: TraceError) -> SourceError {
    let detail = format!("{err:?}");
    if detail.contains("-2147024891") || detail.contains("Access is denied") {
        SourceError::PermissionDenied(format!(
            "starting ETW session requires Administrator or Performance Log Users: {detail}"
        ))
    } else {
        SourceError::Unavailable(detail)
    }
}

#[repr(C)]
struct PropertiesWithName {
    props: EVENT_TRACE_PROPERTIES,
    name: [u16; 1024],
}

/// `ControlTraceW(EVENT_TRACE_CONTROL_QUERY)` for a real-time session by
/// name.
pub fn query_session_stats(name: &str) -> Result<SessionStats, SourceError> {
    // SAFETY: EVENT_TRACE_PROPERTIES is plain data; all-zero is valid.
    let mut buf: Box<PropertiesWithName> = Box::new(unsafe { std::mem::zeroed() });
    buf.props.Wnode.BufferSize = std::mem::size_of::<PropertiesWithName>() as u32;
    buf.props.LoggerNameOffset = std::mem::offset_of!(PropertiesWithName, name) as u32;
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `buf` is sized as declared in `Wnode.BufferSize`; `wide` is
    // NUL-terminated and outlives the call.
    let status = unsafe {
        ControlTraceW(
            CONTROLTRACE_HANDLE { Value: 0 },
            PCWSTR(wide.as_ptr()),
            &mut buf.props,
            EVENT_TRACE_CONTROL_QUERY,
        )
    };
    match status.0 {
        0 => Ok(SessionStats {
            events_lost: buf.props.EventsLost,
            real_time_buffers_lost: buf.props.RealTimeBuffersLost,
            log_buffers_lost: buf.props.LogBuffersLost,
            buffers_written: buf.props.BuffersWritten,
        }),
        ERROR_WMI_INSTANCE_NOT_FOUND => Err(SourceError::Unavailable(format!(
            "ETW session '{name}' is not running"
        ))),
        ERROR_ACCESS_DENIED => Err(SourceError::PermissionDenied(format!(
            "querying ETW session '{name}'"
        ))),
        code => Err(SourceError::Io(format!(
            "ControlTraceW(QUERY) failed: Win32 error {code}"
        ))),
    }
}

/// Kernel-Network [`FlowSource`] on the shared session.
pub struct EtwFlowSource {
    session: Arc<EtwSession>,
    flusher: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl EtwFlowSource {
    /// How often quiet coalesced events are checked for age.
    const FLUSH_TICK: Duration = Duration::from_millis(50);

    pub fn new(session: Arc<EtwSession>) -> Self {
        Self {
            session,
            flusher: Mutex::new(None),
        }
    }
}

#[async_trait]
impl FlowSource for EtwFlowSource {
    fn name(&self) -> &str {
        "network.etw"
    }

    fn capabilities(&self) -> NetworkCapabilities {
        NetworkCapabilities {
            mode: CollectionMode::Full,
            byte_counts_available: true,
            all_processes_visible: true,
            dns_names_available: self.session.dns_attached(),
            service_attribution_available: true,
            events_lost: self.session.events_lost(),
            degraded_reason: None,
            geoip: Default::default(),
        }
    }

    async fn start(&self, events: mpsc::Sender<FlowEvent>) -> Result<(), SourceError> {
        self.session.attach_flows(events).await?;
        let shared = Arc::clone(&self.session.shared);
        let handle = tokio::spawn(async move {
            let mut tick = tokio::time::interval(Self::FLUSH_TICK);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                shared.flush_flows(false);
            }
        });
        if let Some(previous) = lock(&self.flusher).replace(handle) {
            previous.abort();
        }
        Ok(())
    }

    async fn stop(&self) -> Result<(), SourceError> {
        if let Some(flusher) = lock(&self.flusher).take() {
            flusher.abort();
        }
        // Callbacks hold `flows` while they run, so nothing can slip in
        // between the final flush and detaching the sender.
        {
            let mut flows = lock(&self.session.shared.flows);
            if let Some(sender) = flows.as_ref() {
                lock(&self.session.shared.coalescer)
                    .flush(|out| self.session.shared.send_flow(sender, out));
            }
            *flows = None;
        }
        self.session.release_blocking().await
    }
}

/// DNS-Client [`DnsObserver`] on the shared session.
pub struct EtwDnsObserver {
    session: Arc<EtwSession>,
}

impl EtwDnsObserver {
    pub fn new(session: Arc<EtwSession>) -> Self {
        Self { session }
    }
}

#[async_trait]
impl DnsObserver for EtwDnsObserver {
    fn name(&self) -> &str {
        "network.etw.dns"
    }

    async fn start(&self, observations: mpsc::Sender<DnsObservation>) -> Result<(), SourceError> {
        self.session.attach_dns(observations).await
    }

    async fn stop(&self) -> Result<(), SourceError> {
        *lock(&self.session.shared.dns) = None;
        self.session
            .shared
            .dns_attached
            .store(false, Ordering::Relaxed);
        self.session.release_blocking().await
    }
}

#[cfg(test)]
mod tests {
    use std::hint::black_box;

    use super::super::payload::SyntheticRecord;
    use super::*;

    const HEADER_PID: u32 = 77;

    fn record(event_id: u16, version: u8, header_pid: u32, payload: &[u8]) -> SyntheticRecord {
        SyntheticRecord::new(
            KERNEL_NETWORK_PROVIDER,
            event_id,
            version,
            header_pid,
            payload.to_vec(),
        )
    }

    /// The schema parser alone. Needs no ETW session: TDH finds the template
    /// in the registered manifest.
    fn parse(
        record: &EventRecord,
        locator: &SchemaLocator,
    ) -> Result<Option<KernelNetEvent>, String> {
        let schema = locator
            .event_schema(record)
            .map_err(|err| format!("{err:?}"))?;
        let props = ParserProps(Parser::create(record, &schema));
        decode_kernel_network(record.event_id(), record.process_id(), &props)
            .map_err(|err| err.to_string())
    }

    /// Long enough for every template, each byte different.
    fn distinct_payload() -> Vec<u8> {
        (1..=100).collect()
    }

    /// xorshift64: repeatable bytes without a dependency.
    struct Bytes(u64);

    impl Bytes {
        fn payload(&mut self, len: usize) -> Vec<u8> {
            (0..len)
                .map(|_| {
                    self.0 ^= self.0 << 13;
                    self.0 ^= self.0 >> 7;
                    self.0 ^= self.0 << 17;
                    self.0 as u8
                })
                .collect()
        }
    }

    #[test]
    fn fixed_offsets_give_the_parser_result_for_the_registered_manifest() {
        let locator = SchemaLocator::default();
        let mut bytes = Bytes(0x9e37_79b9_7f4a_7c15);
        for id in kernel_network_event_ids() {
            let mut mapped = distinct_payload();
            for address in [8, 24] {
                mapped[address..address + 10].fill(0);
                mapped[address + 10..address + 12].fill(0xff);
            }
            let mut payloads = vec![distinct_payload(), vec![0; 100], mapped];
            payloads.extend((0..200).map(|_| bytes.payload(100)));
            let without_pid = payloads.clone().into_iter().map(|mut payload| {
                payload[..4].fill(0);
                payload
            });
            payloads.extend(without_pid.collect::<Vec<_>>());
            for payload in &payloads {
                for header_pid in [0, HEADER_PID] {
                    let synthetic = record(id, 0, header_pid, payload);
                    let fixed = decode_kernel_network_fixed(id, 0, header_pid, payload).unwrap();
                    assert_eq!(
                        parse(synthetic.record(), &locator),
                        Ok(fixed),
                        "id {id} payload {payload:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_parser_needs_as_many_bytes_as_the_fixed_offsets() {
        let locator = SchemaLocator::default();
        for (ids, needed) in [
            ([10, 11, 12, 13, 15, 42, 43], 20),
            ([26, 27, 28, 29, 31, 58, 59], 44),
        ] {
            for id in ids {
                for len in 0..needed {
                    let synthetic = record(id, 0, HEADER_PID, &distinct_payload()[..len]);
                    let parsed = parse(synthetic.record(), &locator);
                    assert!(parsed.is_err(), "id {id} length {len}");
                }
                let synthetic = record(id, 0, HEADER_PID, &distinct_payload()[..needed]);
                let fixed =
                    decode_kernel_network_fixed(id, 0, HEADER_PID, user_data(synthetic.record()));
                assert_eq!(
                    parse(synthetic.record(), &locator),
                    Ok(fixed.unwrap()),
                    "id {id}"
                );
            }
        }
    }

    #[test]
    fn each_id_moves_from_the_parser_to_the_fixed_offsets() {
        let session = EtwSession::new("unit-test, never started");
        let shared = &session.shared;
        let (locator, layouts) = (SchemaLocator::default(), LayoutChecks::new());
        let payload = distinct_payload();
        let needed = u64::from(LayoutChecks::REQUIRED_AGREEMENTS);
        for (index, id) in kernel_network_event_ids().into_iter().enumerate() {
            let synthetic = record(id, 0, HEADER_PID, &payload);
            let expected = parse(synthetic.record(), &locator).unwrap();
            assert!(expected.is_some());
            for _ in 0..needed + 10 {
                let decoded = shared.decode_network(synthetic.record(), &locator, &layouts);
                assert_eq!(decoded, expected);
            }
            assert!(layouts.is_confirmed(id));
            let parsed = session.counters().net_parser_events;
            assert_eq!(parsed, needed * (index as u64 + 1));
        }
        assert_eq!(session.counters().decode_errors, 0);

        // A confirmed id still sends what the offsets do not cover to the parser.
        let before = session.counters();
        let short = record(10, 0, HEADER_PID, &payload[..19]);
        let other_version = record(10, 9, HEADER_PID, &payload);
        for synthetic in [short, other_version] {
            let decoded = shared.decode_network(synthetic.record(), &locator, &layouts);
            assert_eq!(decoded, None);
        }
        let after = session.counters();
        assert_eq!(after.net_parser_events, before.net_parser_events + 2);
        assert_eq!(after.decode_errors, before.decode_errors + 2);
        assert!(layouts.is_confirmed(10));
    }

    /// Timing record: one event decoded through each path.
    #[test]
    #[ignore = "timing"]
    fn timing_parser_and_fixed_offsets() {
        const BATCHES: usize = 101;
        const ROUNDS: u32 = 10_000;

        /// Returns the median; the fastest batch is the one least disturbed by
        /// other work on the machine.
        fn time(label: &str, mut decode: impl FnMut() -> Option<KernelNetEvent>) -> f64 {
            let mut batches: Vec<f64> = (0..BATCHES)
                .map(|_| {
                    let start = Instant::now();
                    for _ in 0..ROUNDS {
                        black_box(decode());
                    }
                    start.elapsed().as_nanos() as f64 / f64::from(ROUNDS)
                })
                .collect();
            batches.sort_by(f64::total_cmp);
            let (fastest, median) = (batches[0], batches[BATCHES / 2]);
            eprintln!("{label}: median {median:.1}, fastest {fastest:.1} ns per event");
            median
        }

        let session = EtwSession::new("unit-test, never started");
        let shared = &session.shared;
        let locator = SchemaLocator::default();
        for (family, id, address_len) in [("IPv4", 11, 4), ("IPv6", 27, 16)] {
            let payload = &distinct_payload()[..60];
            let synthetic = record(id, 0, HEADER_PID, payload);
            let event = synthetic.record();
            let parser = time(&format!("{family} parser"), || {
                parse(black_box(event), &locator).unwrap()
            });
            let fixed = time(&format!("{family} fixed offsets"), || {
                decode_kernel_network_fixed(id, 0, HEADER_PID, user_data(black_box(event))).unwrap()
            });
            let layouts = LayoutChecks::new();
            let confirmed = time(&format!("{family} callback decode, confirmed"), || {
                shared.decode_network(black_box(event), &locator, &layouts)
            });
            assert!(layouts.is_confirmed(id));

            // Equal addresses never pin their fields, so this stays unconfirmed.
            let mut loopback = payload.to_vec();
            loopback.copy_within(8..8 + address_len, 8 + address_len);
            let loopback = record(id, 0, HEADER_PID, &loopback);
            let layouts = LayoutChecks::new();
            time(&format!("{family} callback decode, unconfirmed"), || {
                shared.decode_network(black_box(loopback.record()), &locator, &layouts)
            });
            assert!(!layouts.is_confirmed(id));
            assert!(fixed < parser && confirmed < parser);
        }
    }
}
