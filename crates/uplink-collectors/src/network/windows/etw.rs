//! Privileged path: one private real-time ferrisetw `UserTrace` session
//! (`ArcaneUplink-Net`) with `Microsoft-Windows-Kernel-Network` and
//! `Microsoft-Windows-DNS-Client`, shared by [`EtwFlowSource`] and
//! [`EtwDnsObserver`]. The session starts when the first of them starts and
//! stops when both have stopped. Observation only: no WFP filters.
//!
//! - Stale sessions: [`EtwSession`] stops any session with the same name
//!   before starting (ferrisetw's `stop_if_exist` does the same again).
//! - `EventsLost`: ferrisetw 1.2 has no accessor, so
//!   [`query_session_stats`] calls `ControlTraceW(EVENT_TRACE_CONTROL_QUERY)`
//!   by name (spike 0-3).
//! - Hot path: the callback returns early for ignored event ids, decodes
//!   into a fixed-size [`FlowEvent`] and `try_send`s it; drops are counted.
//!   Process start-time lookups hit a cache (one `OpenProcess` per new PID
//!   per revalidation window). Attribution, service names, signer and
//!   enrichment run later on the pump, never here.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use async_trait::async_trait;
use ferrisetw::parser::Parser;
use ferrisetw::provider::{Provider, TraceFlags};
use ferrisetw::trace::{stop_trace_by_name, TraceError, UserTrace};
use ferrisetw::{EventRecord, SchemaLocator};
use tokio::sync::mpsc;
use uplink_proto::network::{CollectionMode, NetworkCapabilities};
use windows::core::PCWSTR;
use windows::Win32::System::Diagnostics::Etw::{
    ControlTraceW, CONTROLTRACE_HANDLE, EVENT_TRACE_CONTROL_QUERY, EVENT_TRACE_PROPERTIES,
};

use super::super::common::{DnsObservation, DnsObserver, FlowEvent, FlowSource};
use super::events::{
    classify, decode_dns, decode_kernel_network, filetime_to_unix_ms, to_flow_event,
    ConnectionDirections, EventProperties, DNS_CLIENT_PROVIDER, DNS_RESULT_EVENT_IDS,
    KERNEL_NETWORK_PROVIDER,
};
use super::process::{ProcessKeyCache, Win32ProcessInfo};
use crate::error::SourceError;

pub const SESSION_NAME: &str = "ArcaneUplink-Net";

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

    fn string(&self, name: &str) -> Option<String> {
        self.0.try_parse::<String>(name).ok()
    }
}

/// In-process counters for the session (not ETW's own loss counters).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EtwCounters {
    pub net_events: u64,
    pub dns_events: u64,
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
    dns: Mutex<Option<mpsc::Sender<DnsObservation>>>,
    dns_attached: AtomicBool,
    decoder: Mutex<Decoder>,
    net_events: AtomicU64,
    dns_events: AtomicU64,
    decode_errors: AtomicU64,
    channel_dropped: AtomicU64,
}

impl Shared {
    fn on_kernel_network(&self, record: &EventRecord, locator: &SchemaLocator) {
        let event_id = record.event_id();
        if classify(event_id).is_none() {
            return;
        }
        let flows = lock(&self.flows);
        let Some(sender) = flows.as_ref() else {
            return;
        };
        self.net_events.fetch_add(1, Ordering::Relaxed);
        let Ok(schema) = locator.event_schema(record) else {
            self.decode_errors.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let props = ParserProps(Parser::create(record, &schema));
        let decoded = match decode_kernel_network(event_id, record.process_id(), &props) {
            Ok(Some(decoded)) => decoded,
            Ok(None) => return,
            Err(_) => {
                self.decode_errors.fetch_add(1, Ordering::Relaxed);
                return;
            }
        };
        let ts_unix_ms = filetime_to_unix_ms(record.raw_timestamp());
        let event = {
            let mut decoder = lock(&self.decoder);
            let direction = decoder.directions.observe(&decoded);
            let process = decoder.processes.resolve(decoded.pid, Instant::now());
            to_flow_event(&decoded, process, direction, ts_unix_ms)
        };
        if let Some(event) = event {
            if sender.try_send(event).is_err() {
                self.channel_dropped.fetch_add(1, Ordering::Relaxed);
            }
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
                dns: Mutex::new(None),
                dns_attached: AtomicBool::new(false),
                decoder: Mutex::new(Decoder {
                    directions: ConnectionDirections::default(),
                    processes: ProcessKeyCache::new(
                        Win32ProcessInfo,
                        ProcessKeyCache::<Win32ProcessInfo>::DEFAULT_REVALIDATE,
                    ),
                }),
                net_events: AtomicU64::new(0),
                dns_events: AtomicU64::new(0),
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

    /// Last `EventsLost` read by [`Self::refresh_stats`].
    pub fn events_lost(&self) -> u64 {
        self.events_lost.load(Ordering::Relaxed)
    }

    pub fn counters(&self) -> EtwCounters {
        EtwCounters {
            net_events: self.shared.net_events.load(Ordering::Relaxed),
            dns_events: self.shared.dns_events.load(Ordering::Relaxed),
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

        let net = Arc::clone(&self.shared);
        let net_provider = Provider::by_guid(KERNEL_NETWORK_PROVIDER)
            .add_callback(move |record: &EventRecord, locator: &SchemaLocator| {
                net.on_kernel_network(record, locator)
            })
            .build();
        let dns = Arc::clone(&self.shared);
        let dns_provider = Provider::by_guid(DNS_CLIENT_PROVIDER)
            .add_callback(move |record: &EventRecord, locator: &SchemaLocator| {
                dns.on_dns_client(record, locator)
            })
            .trace_flags(TraceFlags::EVENT_ENABLE_PROPERTY_PROCESS_START_KEY)
            .build();
        let started = UserTrace::new()
            .named(self.name.clone())
            .enable(net_provider)
            .enable(dns_provider)
            .start_and_process()
            .map_err(map_trace_error)?;
        self.events_lost.store(0, Ordering::Relaxed);
        *trace = Some(started);
        Ok(())
    }

    /// Stops the session once neither sink is attached. Blocking.
    pub fn release_if_idle(&self) -> Result<(), SourceError> {
        let mut trace = lock(&self.trace);
        if lock(&self.shared.flows).is_some() || lock(&self.shared.dns).is_some() {
            return Ok(());
        }
        if let Some(running) = trace.take() {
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
}

impl EtwFlowSource {
    pub fn new(session: Arc<EtwSession>) -> Self {
        Self { session }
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
        }
    }

    async fn start(&self, events: mpsc::Sender<FlowEvent>) -> Result<(), SourceError> {
        self.session.attach_flows(events).await
    }

    async fn stop(&self) -> Result<(), SourceError> {
        *lock(&self.session.shared.flows) = None;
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
