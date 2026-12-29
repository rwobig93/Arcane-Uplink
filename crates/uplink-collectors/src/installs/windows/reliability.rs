//! Reliability records - crashes, hangs, service and update failures,
//! unexpected shutdowns, hardware and disk errors - read from the Windows
//! `Application` and `System` event logs with `EvtQuery`, which works
//! unelevated. `Win32_ReliabilityRecords` (Reliability Monitor's WMI view)
//! was not used: it needs COM/WMI and non-admin access to it is not reliable,
//! and it is itself a view over these same event-log sources.
//!
//! Tracked providers and event ids:
//!
//! Application log
//! - `Application Error` 1000 - crash (named `EventData`)
//! - `Application Hang` 1002 - hang (named `EventData`)
//! - `.NET Runtime` 1026 - unhandled managed exception (positional text)
//! - `MsiInstaller` 11708 - installation failed (positional text)
//! - `Windows Error Reporting` 1001 - report for a failure not already
//!   covered by the entries above
//!
//! System log
//! - `Microsoft-Windows-Kernel-Power` 41 and `EventLog` 6008 - unexpected
//!   shutdown
//! - `Microsoft-Windows-WER-SystemErrorReporting` (also seen as `BugCheck`)
//!   1001 - system crash (bugcheck)
//! - `Service Control Manager` 7031, 7034, 7000, 7009 - service failure
//! - `Microsoft-Windows-WindowsUpdateClient` 20 - update installation failure
//! - `Microsoft-Windows-WHEA-Logger` 17, 18, 19, 20 - hardware error; the
//!   severity comes from the event level, never from the id
//! - `disk` 7, 11, 51, 153 and `Ntfs` 55 / `Microsoft-Windows-Ntfs` 140 -
//!   disk and file system errors
//!
//! [`Channel::parse`] and [`Coalescer`] are pure; [`Channel::read_after`] and
//! [`Channel::status`] touch the live log.

use std::collections::{BTreeMap, HashMap};

use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;
use uplink_core::identity::AppIdentity;
use uplink_core::DisplayPath;
use uplink_proto::installs::{
    PackageSourceKind, ReliabilityEvent, ReliabilityKind, SourceAvailability, SourceStatus,
};

use super::eventlog::{
    self, extract_all_data, extract_event_id, extract_level, extract_named_data, extract_provider,
    extract_record_id, extract_time_created_unix_ms,
};
use crate::error::SourceError;

/// Records read per call; a first read takes the newest ones.
const MAX_PER_READ: usize = 500;
/// A first read only looks this far back (30 days).
const FIRST_READ_WINDOW_MS: u64 = 2_592_000_000;
/// Raw hardware/disk records kept per poll so a flooding device cannot stall
/// the loop; the newest win.
const MAX_NOISY_PER_READ: usize = 200;
/// Identical noisy records closer together than this collapse into one.
const COALESCE_WINDOW_MS: i64 = 10 * 60 * 1000;
/// A repeat of an emitted noisy record within this long is dropped.
const REPEAT_SUPPRESSION_MS: i64 = 60 * 60 * 1000;
/// Suppression entries older than this are forgotten.
const NOISE_RETENTION_MS: i64 = 24 * 60 * 60 * 1000;

const SYSTEM_APP: &str = "Windows";

/// Cursor key holding the persisted [`Coalescer`] state.
pub fn noise_source() -> PackageSourceKind {
    PackageSourceKind::Other("reliability-noise".into())
}

/// One event log read as a reliability source.
pub struct Channel {
    name: &'static str,
    cursor_key: &'static str,
    tracked: &'static [(&'static str, u32)],
}

const APPLICATION: Channel = Channel {
    name: "Application",
    cursor_key: "reliability",
    tracked: &[
        ("Application Error", 1000),
        ("Application Hang", 1002),
        (".NET Runtime", 1026),
        ("MsiInstaller", 11708),
        ("Windows Error Reporting", 1001),
    ],
};

const SYSTEM: Channel = Channel {
    name: "System",
    cursor_key: "reliability-system",
    tracked: &[
        ("Microsoft-Windows-Kernel-Power", 41),
        ("EventLog", 6008),
        ("Microsoft-Windows-WER-SystemErrorReporting", 1001),
        ("BugCheck", 1001),
        ("Service Control Manager", 7031),
        ("Service Control Manager", 7034),
        ("Service Control Manager", 7000),
        ("Service Control Manager", 7009),
        ("Microsoft-Windows-WindowsUpdateClient", 20),
        ("Microsoft-Windows-WHEA-Logger", 17),
        ("Microsoft-Windows-WHEA-Logger", 18),
        ("Microsoft-Windows-WHEA-Logger", 19),
        ("Microsoft-Windows-WHEA-Logger", 20),
        ("disk", 7),
        ("disk", 11),
        ("disk", 51),
        ("disk", 153),
        ("Ntfs", 55),
        ("Microsoft-Windows-Ntfs", 140),
    ],
};

static CHANNELS: [Channel; 2] = [APPLICATION, SYSTEM];

/// A parsed record plus the event id the coalescer fingerprints on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub event: ReliabilityEvent,
    pub event_id: u32,
}

impl Record {
    fn is_noisy(&self) -> bool {
        matches!(
            self.event.kind,
            ReliabilityKind::HardwareError | ReliabilityKind::DiskError
        )
    }

    fn is_fatal(&self) -> bool {
        self.event.details.get("Severity").map(String::as_str) == Some("Fatal")
    }

    fn fingerprint(&self) -> String {
        let clean = |text: &str| text.replace(['\t', '\n', '\r'], " ");
        format!(
            "{}|{}|{}",
            clean(&self.event.provider),
            self.event_id,
            clean(&self.event.app_name)
        )
    }
}

/// The event logs read for reliability records.
pub struct ReliabilityLog;

impl ReliabilityLog {
    pub fn channels() -> &'static [Channel] {
        &CHANNELS
    }
}

impl Channel {
    /// Source label for the capability entry and the `EventRecordID` cursor.
    pub fn source(&self) -> PackageSourceKind {
        PackageSourceKind::Other(self.cursor_key.into())
    }

    /// XPath selecting every tracked provider/id, after `after_record_id`.
    /// Without a cursor only the last 30 days are selected.
    pub fn filter(&self, after_record_id: Option<u64>) -> String {
        let tracked = self
            .tracked
            .iter()
            .map(|(provider, id)| format!("(Provider[@Name='{provider}'] and EventID={id})"))
            .collect::<Vec<_>>()
            .join(" or ");
        match after_record_id {
            Some(after) => format!("*[System[({tracked}) and EventRecordID > {after}]]"),
            None => format!(
                "*[System[({tracked}) and TimeCreated[timediff(@SystemTime) <= {FIRST_READ_WINDOW_MS}]]]"
            ),
        }
    }

    /// Parses one rendered event; `None` for untracked or malformed records.
    #[cfg(test)]
    fn parse(&self, xml: &str) -> Option<ReliabilityEvent> {
        self.parse_record(xml).map(|record| record.event)
    }

    fn parse_record(&self, xml: &str) -> Option<Record> {
        let provider = extract_provider(xml)?;
        let event_id = extract_event_id(xml)?;
        let (tracked_provider, _) = self
            .tracked
            .iter()
            .find(|(name, id)| *id == event_id && name.eq_ignore_ascii_case(&provider))?;
        let mut fields = Fields::for_event(tracked_provider, event_id, xml)?;
        fields
            .details
            .insert("Event ID".into(), event_id.to_string());
        fields.details.insert("Log".into(), self.name.into());
        Some(Record {
            event: ReliabilityEvent {
                kind: fields.kind,
                app_identity_id: fields
                    .exe_path
                    .as_deref()
                    .map(|path| AppIdentity::derive_id(path, None, None)),
                app_name: fields.app_name,
                exe_path: fields.exe_path,
                app_version: fields.app_version,
                ts_unix_ms: extract_time_created_unix_ms(xml)?,
                source_record_id: extract_record_id(xml)?,
                provider,
                message: fields.message,
                details: fields.details,
            },
            event_id,
        })
    }

    /// Tracked records after `after_record_id`, oldest first, with hardware
    /// and disk records capped to the newest [`MAX_NOISY_PER_READ`]. Blocking.
    pub fn read_after(&self, after_record_id: Option<u64>) -> Result<Vec<Record>, SourceError> {
        let rendered =
            eventlog::query_recent(self.name, Some(&self.filter(after_record_id)), MAX_PER_READ)?;
        let newest_first = rendered
            .iter()
            .filter_map(|event| self.parse_record(&event.xml))
            .collect();
        let mut records = cap_noisy(newest_first, MAX_NOISY_PER_READ);
        records.reverse();
        Ok(records)
    }

    /// Probes the log with one query. Blocking.
    pub fn status(&self) -> SourceStatus {
        let availability = match eventlog::query_recent(self.name, Some(&self.filter(None)), 1) {
            Ok(_) => SourceAvailability::Available,
            Err(err) => SourceAvailability::Unavailable {
                reason: format!("{} event log is not readable: {err}", self.name),
            },
        };
        SourceStatus {
            source: self.source(),
            availability,
            live_changes: false,
        }
    }
}

/// Keeps every non-noisy record and the first `cap` noisy ones of a
/// newest-first list.
fn cap_noisy(newest_first: Vec<Record>, cap: usize) -> Vec<Record> {
    let mut noisy = 0usize;
    newest_first
        .into_iter()
        .filter(|record| {
            if !record.is_noisy() {
                return true;
            }
            noisy += 1;
            noisy <= cap
        })
        .collect()
}

/// Collapses and rate-limits hardware and disk records; every other record
/// passes through unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Coalescer {
    last_emitted: HashMap<String, i64>,
}

struct Group {
    fingerprint: Option<String>,
    record: Record,
    occurrences: u32,
    last_ts: i64,
}

impl Coalescer {
    /// Restores state written by [`Coalescer::serialize`]; malformed lines
    /// are ignored.
    pub fn deserialize(text: &str) -> Self {
        let last_emitted = text
            .lines()
            .filter_map(|line| {
                let (ts, fingerprint) = line.split_once('\t')?;
                Some((fingerprint.to_string(), ts.parse().ok()?))
            })
            .collect();
        Self { last_emitted }
    }

    /// One `timestamp<TAB>fingerprint` line per entry, oldest first.
    pub fn serialize(&self) -> String {
        let mut entries: Vec<_> = self.last_emitted.iter().collect();
        entries.sort_by(|a, b| a.1.cmp(b.1).then_with(|| a.0.cmp(b.0)));
        entries
            .into_iter()
            .map(|(fingerprint, ts)| format!("{ts}\t{fingerprint}\n"))
            .collect()
    }

    /// Returns the records to store, oldest first. Noisy records within
    /// [`COALESCE_WINDOW_MS`] of an identical one merge into it; a merged
    /// record within [`REPEAT_SUPPRESSION_MS`] of the last emitted identical
    /// one is dropped unless it is fatal.
    pub fn admit(&mut self, records: Vec<Record>, now_ms: i64) -> Vec<ReliabilityEvent> {
        let retention_ms = NOISE_RETENTION_MS.unsigned_abs();
        self.last_emitted
            .retain(|_, ts| now_ms.abs_diff(*ts) <= retention_ms);

        let mut groups: Vec<Group> = Vec::new();
        let mut open: HashMap<String, usize> = HashMap::new();
        for record in records {
            let ts = record.event.ts_unix_ms;
            if !record.is_noisy() {
                groups.push(Group {
                    fingerprint: None,
                    record,
                    occurrences: 1,
                    last_ts: ts,
                });
                continue;
            }
            let fingerprint = record.fingerprint();
            if let Some(&index) = open.get(&fingerprint) {
                let group = &mut groups[index];
                if ts - group.record.event.ts_unix_ms <= COALESCE_WINDOW_MS {
                    group.occurrences += 1;
                    group.last_ts = group.last_ts.max(ts);
                    continue;
                }
            }
            open.insert(fingerprint.clone(), groups.len());
            groups.push(Group {
                fingerprint: Some(fingerprint),
                record,
                occurrences: 1,
                last_ts: ts,
            });
        }

        let mut out = Vec::new();
        for group in groups {
            let Group {
                fingerprint,
                mut record,
                occurrences,
                last_ts,
            } = group;
            if let Some(fingerprint) = fingerprint {
                let ts = record.event.ts_unix_ms;
                // An entry far ahead comes from a clock that has since gone
                // back; it neither suppresses this record nor stays.
                let repeated = self
                    .last_emitted
                    .get(&fingerprint)
                    .copied()
                    .filter(|last| ts.abs_diff(*last) < REPEAT_SUPPRESSION_MS.unsigned_abs());
                if repeated.is_some() && !record.is_fatal() {
                    continue;
                }
                let last = repeated.map_or(ts, |last| last.max(ts));
                self.last_emitted.insert(fingerprint, last);
                if occurrences > 1 {
                    let details = &mut record.event.details;
                    details.insert("Occurrences".into(), occurrences.to_string());
                    details.insert("First seen".into(), format_time(ts));
                    details.insert("Last seen".into(), format_time(last_ts));
                }
            }
            out.push(record.event);
        }
        out
    }
}

fn format_time(unix_ms: i64) -> String {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(unix_ms) * 1_000_000)
        .ok()
        .and_then(|time| time.format(&Rfc3339).ok())
        .unwrap_or_else(|| unix_ms.to_string())
}

type Named<'a> = &'a dyn Fn(&str) -> Option<String>;

/// The record fields a provider/id specific parser produces.
struct Fields {
    kind: ReliabilityKind,
    app_name: String,
    exe_path: Option<String>,
    app_version: Option<String>,
    message: Option<String>,
    details: BTreeMap<String, String>,
}

impl Fields {
    fn new(kind: ReliabilityKind, app_name: impl Into<String>) -> Self {
        Self {
            kind,
            app_name: app_name.into(),
            exe_path: None,
            app_version: None,
            message: None,
            details: BTreeMap::new(),
        }
    }

    fn message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }

    fn detail(mut self, label: &str, value: Option<String>) -> Self {
        if let Some(value) = value.filter(|v| !v.trim().is_empty()) {
            self.details.insert(label.into(), value.trim().to_string());
        }
        self
    }

    fn for_event(provider: &str, event_id: u32, xml: &str) -> Option<Self> {
        let named = |name: &str| extract_named_data(xml, name).filter(|v| !v.trim().is_empty());
        match (provider, event_id) {
            ("Application Error", 1000) => Self::application_error(&named),
            ("Application Hang", 1002) => Self::application_hang(&named),
            (".NET Runtime", 1026) => Self::dotnet_runtime(xml),
            ("MsiInstaller", 11708) => Self::msi_install_failed(xml),
            ("Windows Error Reporting", 1001) => Self::error_report(&named),
            ("Microsoft-Windows-Kernel-Power", 41) => Some(Self::kernel_power(&named)),
            ("EventLog", 6008) => Some(Self::previous_shutdown(xml)),
            ("Microsoft-Windows-WER-SystemErrorReporting" | "BugCheck", 1001) => {
                Some(Self::bugcheck(&named))
            }
            ("Service Control Manager", _) => Self::service(event_id, &named),
            ("Microsoft-Windows-WindowsUpdateClient", 20) => Self::update_failure(&named),
            ("Microsoft-Windows-WHEA-Logger", _) => Self::hardware_error(event_id, xml, &named),
            ("disk", _) => Self::disk(event_id, xml),
            ("Ntfs" | "Microsoft-Windows-Ntfs", _) => Self::ntfs(event_id, &named),
            _ => None,
        }
    }

    fn application_error(named: Named) -> Option<Self> {
        let known = |name: &str| named(name).filter(|v| v != "unknown");
        let module = named("ModuleName");
        let message = named("ExceptionCode").map(|code| match &module {
            Some(module) => format!("exception 0x{code} in {module}"),
            None => format!("exception 0x{code}"),
        });
        let mut fields = Self::new(ReliabilityKind::Crash, named("AppName")?)
            .detail(
                "Exception code",
                named("ExceptionCode").map(|code| format!("0x{code}")),
            )
            .detail("Fault offset", named("FaultingOffset"))
            .detail("Faulting module", module.filter(|v| v != "unknown"))
            .detail("Faulting module version", known("ModuleVersion"))
            .detail("Process id", named("ProcessId"))
            .detail("Report id", named("IntegratorReportId"));
        fields.exe_path = named("AppPath");
        fields.app_version = named("AppVersion");
        fields.message = message;
        Some(fields)
    }

    fn application_hang(named: Named) -> Option<Self> {
        let mut fields = Self::new(ReliabilityKind::Hang, named("AppName")?)
            .detail("Hang type", named("HangType"));
        fields.exe_path = named("ExeFileName");
        fields.app_version = named("AppVersion");
        fields.message = named("HangType");
        Some(fields)
    }

    fn dotnet_runtime(xml: &str) -> Option<Self> {
        let text = extract_all_data(xml).into_iter().next()?.trim().to_string();
        let app_name = text
            .lines()
            .find_map(|line| line.trim().strip_prefix("Application: "))?
            .trim()
            .to_string();
        Some(Self::new(ReliabilityKind::Crash, app_name).message(text))
    }

    fn msi_install_failed(xml: &str) -> Option<Self> {
        let text = extract_all_data(xml).into_iter().next()?.trim().to_string();
        let rest = text.strip_prefix("Product: ")?;
        let (product, error) = match rest.split_once(" -- ") {
            Some((product, error)) => (product, Some(error.to_string())),
            None => (rest, None),
        };
        let product = product.trim().to_string();
        Some(
            Self::new(ReliabilityKind::InstallFailure, product.clone())
                .message(text.clone())
                .detail("Product", Some(product))
                .detail("Error", error),
        )
    }

    /// Windows Error Reporting summary; failures already reported through
    /// their own provider are skipped.
    fn error_report(named: Named) -> Option<Self> {
        const COVERED: [&str; 5] = ["APPCRASH", "AppHangB1", "BEX", "BEX64", "clr20r3"];
        let event_name = named("EventName")?;
        if COVERED
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&event_name))
        {
            return None;
        }
        let first = named("P1");
        let (kind, app_name) = if event_name.eq_ignore_ascii_case("LiveKernelEvent") {
            (
                ReliabilityKind::SystemCrash,
                match &first {
                    Some(code) => format!("Live kernel event {code}"),
                    None => "Live kernel event".to_string(),
                },
            )
        } else {
            (
                ReliabilityKind::Crash,
                first.unwrap_or_else(|| event_name.clone()),
            )
        };
        let signature = (1..=10)
            .filter_map(|n| named(&format!("P{n}")))
            .collect::<Vec<_>>()
            .join(", ");
        let report_path = named("AttachedFiles").and_then(|files| {
            files
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(|line| DisplayPath::normalise(line).into_owned())
        });
        Some(
            Self::new(kind, app_name)
                .message(format!("Windows reported a {event_name} problem"))
                .detail("Problem type", Some(event_name))
                .detail("Problem signature", Some(signature))
                .detail("Report path", report_path)
                .detail("Report id", named("ReportId")),
        )
    }

    fn kernel_power(named: Named) -> Self {
        let code = named("BugcheckCode")
            .and_then(|code| code.trim().parse::<u64>().ok())
            .filter(|code| *code != 0);
        let active = |name: &str| named(name).filter(|v| v.trim() != "0");
        let mut fields =
            Self::new(ReliabilityKind::UnexpectedShutdown, SYSTEM_APP).message(match code {
                Some(code) => format!("The system restarted after a stop error (0x{code:X})"),
                None => "The system restarted without shutting down cleanly".to_string(),
            });
        if let Some(code) = code {
            fields = fields.detail("Bugcheck code", Some(format!("0x{code:X}")));
            for n in 1..=4 {
                fields = fields.detail(
                    &format!("Bugcheck parameter {n}"),
                    named(&format!("BugcheckParameter{n}")),
                );
            }
        }
        fields
            .detail(
                "During sleep",
                active("SleepInProgress").map(|_| "Yes".into()),
            )
            .detail(
                "Power button held",
                active("PowerButtonTimestamp").map(|_| "Yes".into()),
            )
    }

    fn previous_shutdown(xml: &str) -> Self {
        let clean = |text: String| text.replace(['?', '\u{200e}', '\u{200f}'], "");
        let mut data = extract_all_data(xml).into_iter().map(clean);
        let time = data.next().unwrap_or_default();
        let date = data.next().unwrap_or_default();
        let when = format!("{} {}", time.trim(), date.trim());
        Self::new(ReliabilityKind::UnexpectedShutdown, SYSTEM_APP)
            .message("The previous shutdown was unexpected")
            .detail("Previous shutdown", Some(when))
    }

    fn bugcheck(named: Named) -> Self {
        Self::new(ReliabilityKind::SystemCrash, SYSTEM_APP)
            .message("The computer restarted after a stop error")
            .detail("Bugcheck code", named("param1"))
            .detail(
                "Dump path",
                named("param2").map(|path| DisplayPath::normalise(&path).into_owned()),
            )
            .detail("Report id", named("param3"))
    }

    fn service(event_id: u32, named: Named) -> Option<Self> {
        let seconds = |value: Option<String>| {
            value
                .and_then(|ms| ms.trim().parse::<u64>().ok())
                .map(|ms| format!("{} seconds", ms / 1000))
        };
        let fields = match event_id {
            7031 | 7034 => {
                let service = named("param1")?;
                let fields = Self::new(ReliabilityKind::ServiceFailure, service.clone())
                    .message(format!("{service} stopped unexpectedly"))
                    .detail("Service", Some(service))
                    .detail("Times it has stopped", named("param2"));
                if event_id == 7031 {
                    fields
                        .detail("Recovery action", named("param5"))
                        .detail("Recovery delay", seconds(named("param3")))
                } else {
                    fields
                }
            }
            7000 => {
                let service = named("param1")?;
                Self::new(ReliabilityKind::ServiceFailure, service.clone())
                    .message(format!("{service} failed to start"))
                    .detail("Service", Some(service))
                    .detail(
                        "Error code",
                        named("param2").map(|v| v.trim_start_matches("%%").to_string()),
                    )
            }
            7009 => {
                let service = named("param2")?;
                Self::new(ReliabilityKind::ServiceFailure, service.clone())
                    .message(format!("{service} did not start in time"))
                    .detail("Service", Some(service))
                    .detail("Start timeout", seconds(named("param1")))
            }
            _ => return None,
        };
        Some(fields)
    }

    fn update_failure(named: Named) -> Option<Self> {
        let title = named("updateTitle")?;
        let code = named("errorCode");
        Some(
            Self::new(ReliabilityKind::UpdateFailure, title.clone())
                .message(match &code {
                    Some(code) => format!("Installing the update failed ({code})"),
                    None => "Installing the update failed".to_string(),
                })
                .detail("Update", Some(title))
                .detail("Error code", code),
        )
    }

    fn hardware_error(event_id: u32, xml: &str, named: Named) -> Option<Self> {
        let severity = match extract_level(xml)? {
            1 | 2 => "Fatal",
            _ => "Corrected",
        };
        let (component, location) = match event_id {
            17 => (
                "PCI Express device",
                named("Bus")
                    .zip(named("Device"))
                    .zip(named("Function"))
                    .map(|((bus, device), function)| {
                        format!("bus {bus}, device {device}, function {function}")
                    }),
            ),
            18..=20 => (
                "Processor core",
                named("ApicId").map(|id| format!("APIC id {id}")),
            ),
            _ => return None,
        };
        let app_name = match &location {
            Some(location) => format!("{component} ({location})"),
            None => component.to_string(),
        };
        Some(
            Self::new(ReliabilityKind::HardwareError, app_name)
                .message(format!(
                    "A {} hardware error was reported by the {}",
                    severity.to_lowercase(),
                    component.to_lowercase()
                ))
                .detail("Severity", Some(severity.into()))
                .detail("Component", Some(component.into()))
                .detail("Location", location)
                .detail("Error source", named("ErrorSource"))
                .detail("Error type", named("ErrorType"))
                .detail("Machine check bank", named("MCABank"))
                .detail("Vendor id", named("VendorID"))
                .detail("Device id", named("DeviceID")),
        )
    }

    fn disk(event_id: u32, xml: &str) -> Option<Self> {
        let (severity, message) = match event_id {
            7 => ("Error", "The disk reported a bad block"),
            11 => ("Error", "The disk controller reported an error"),
            51 => ("Warning", "An error occurred while paging to the disk"),
            153 => ("Warning", "A disk operation had to be retried"),
            _ => return None,
        };
        let data = extract_all_data(xml);
        let device = data
            .iter()
            .find(|value| value.starts_with(r"\Device\"))
            .or_else(|| data.iter().find(|value| !value.trim().is_empty()))
            .map(|value| value.trim().to_string());
        Some(
            Self::new(
                ReliabilityKind::DiskError,
                device.clone().unwrap_or_else(|| "Disk".into()),
            )
            .message(message)
            .detail("Severity", Some(severity.into()))
            .detail("Device", device),
        )
    }

    fn ntfs(event_id: u32, named: Named) -> Option<Self> {
        let fields = match event_id {
            55 => {
                let volume = named("DriveName");
                let device = named("DeviceName");
                Self::new(
                    ReliabilityKind::DiskError,
                    volume.clone().or_else(|| device.clone())?,
                )
                .message("The file system structure is corrupt; run a disk check")
                .detail("Volume", volume)
                .detail("Device", device)
            }
            140 => {
                let device = named("DeviceName");
                let volume = named("VolumeId");
                Self::new(
                    ReliabilityKind::DiskError,
                    device.clone().or_else(|| volume.clone())?,
                )
                .message("Windows could not flush data to the file system log; data may be corrupt")
                .detail("Volume", volume)
                .detail("Device", device)
                .detail("Error code", named("Error"))
            }
            _ => return None,
        };
        Some(fields.detail("Severity", Some("Error".into())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    macro_rules! fixture {
        ($name:literal) => {
            include_str!(concat!(
                "../../../tests/fixtures/installs/windows/reliability_",
                $name,
                ".xml"
            ))
        };
    }

    const CRASH: &str = fixture!("application_error");
    const HANG: &str = fixture!("application_hang");
    const DOTNET: &str = fixture!("dotnet_runtime");
    const MSI: &str = fixture!("msi_install_failed");
    const KERNEL_POWER: &str = fixture!("kernel_power_41");
    const SHUTDOWN_6008: &str = fixture!("eventlog_6008");
    const BUGCHECK: &str = fixture!("bugcheck_1001");
    const SCM_7031: &str = fixture!("scm_7031");
    const SCM_7000: &str = fixture!("scm_7000");
    const UPDATE_20: &str = fixture!("windowsupdate_20");
    const WER: &str = fixture!("wer_1001");
    const WHEA_17: &str = fixture!("whea_17");
    const WHEA_18: &str = fixture!("whea_18");
    const DISK_7: &str = fixture!("disk_7");
    const DISK_153: &str = fixture!("disk_153");
    const NTFS_55: &str = fixture!("ntfs_55");

    fn detail<'a>(event: &'a ReliabilityEvent, label: &str) -> Option<&'a str> {
        event.details.get(label).map(String::as_str)
    }

    #[test]
    fn parses_an_application_error_crash_with_its_identity_and_details() {
        let exe = r"C:\Program Files\Alienware\Alienware Command Center\AW.NotificationUtility.exe";
        let details = [
            ("Exception code", "0xc0000602"),
            ("Fault offset", "00007ffb1720948a"),
            ("Faulting module version", "0.0.0.0"),
            ("Event ID", "1000"),
            ("Log", "Application"),
            ("Process id", "0x95c"),
            ("Report id", "2150533f-0000-0000-0000-000000000000"),
        ]
        .into_iter()
        .map(|(label, value)| (label.to_string(), value.to_string()))
        .collect();
        assert_eq!(
            APPLICATION.parse(CRASH),
            Some(ReliabilityEvent {
                kind: ReliabilityKind::Crash,
                app_name: "AW.NotificationUtility.exe".into(),
                app_identity_id: Some(AppIdentity::derive_id(exe, None, None)),
                exe_path: Some(exe.into()),
                app_version: Some("0.0.0.0".into()),
                ts_unix_ms: 1_789_457_583_392,
                source_record_id: 309_721,
                provider: "Application Error".into(),
                message: Some("exception 0xc0000602 in unknown".into()),
                details,
            })
        );
    }

    #[test]
    fn parses_an_application_hang() {
        let event = APPLICATION.parse(HANG).unwrap();
        assert_eq!(event.kind, ReliabilityKind::Hang);
        assert_eq!(event.app_name, "p4v.exe");
        assert_eq!(
            event.exe_path.as_deref(),
            Some(r"C:\Program Files\Perforce\p4v.exe")
        );
        assert_eq!(event.app_version.as_deref(), Some("2026.2.302.9854"));
        assert_eq!(event.message.as_deref(), Some("Top level window is idle"));
        assert_eq!(
            detail(&event, "Hang type"),
            Some("Top level window is idle")
        );
        assert_eq!(event.ts_unix_ms, 1_789_357_797_927);
        assert_eq!(event.source_record_id, 309_311);
        assert!(event.app_identity_id.is_some());
    }

    #[test]
    fn parses_positional_dotnet_and_msi_failures_without_identity() {
        let dotnet = APPLICATION.parse(DOTNET).unwrap();
        assert_eq!(dotnet.kind, ReliabilityKind::Crash);
        assert_eq!(dotnet.app_name, "Contoso.Tool.exe");
        assert_eq!((dotnet.exe_path, dotnet.app_identity_id), (None, None));
        assert!(dotnet
            .message
            .as_deref()
            .is_some_and(|text| text.contains("System.InvalidOperationException: boom")));

        let msi = APPLICATION.parse(MSI).unwrap();
        assert_eq!(msi.kind, ReliabilityKind::InstallFailure);
        assert_eq!(msi.app_name, "Contoso Tool");
        assert_eq!(msi.provider, "MsiInstaller");
        assert_eq!(msi.source_record_id, 300_002);
        assert_eq!(
            msi.message.as_deref(),
            Some("Product: Contoso Tool -- Installation failed.")
        );
        assert_eq!(detail(&msi, "Product"), Some("Contoso Tool"));
        assert_eq!(detail(&msi, "Error"), Some("Installation failed."));
    }

    #[test]
    fn parses_kernel_power_41_as_an_unexpected_shutdown() {
        let event = SYSTEM.parse(KERNEL_POWER).unwrap();
        assert_eq!(event.kind, ReliabilityKind::UnexpectedShutdown);
        assert_eq!(event.app_name, "Windows");
        assert_eq!(event.source_record_id, 1618);
        assert_eq!(
            event.message.as_deref(),
            Some("The system restarted without shutting down cleanly")
        );
        assert_eq!(detail(&event, "Event ID"), Some("41"));
        assert_eq!(detail(&event, "Log"), Some("System"));
        assert_eq!(event.details.len(), 2);

        let bugcheck = KERNEL_POWER
            .replace(
                "<Data Name='BugcheckCode'>0</Data>",
                "<Data Name='BugcheckCode'>209</Data>",
            )
            .replace(
                "<Data Name='SleepInProgress'>0</Data>",
                "<Data Name='SleepInProgress'>1</Data>",
            );
        let event = SYSTEM.parse(&bugcheck).unwrap();
        assert_eq!(detail(&event, "Bugcheck code"), Some("0xD1"));
        assert_eq!(detail(&event, "Bugcheck parameter 1"), Some("0x0"));
        assert_eq!(detail(&event, "During sleep"), Some("Yes"));
    }

    #[test]
    fn parses_eventlog_6008_previous_shutdown() {
        let event = SYSTEM.parse(SHUTDOWN_6008).unwrap();
        assert_eq!(event.kind, ReliabilityKind::UnexpectedShutdown);
        assert_eq!(event.provider, "EventLog");
        assert_eq!(event.source_record_id, 1589);
        assert_eq!(
            detail(&event, "Previous shutdown"),
            Some("7:48:32 PM 9/20/2026")
        );
    }

    #[test]
    fn parses_a_bugcheck_report_as_a_system_crash() {
        let event = SYSTEM.parse(BUGCHECK).unwrap();
        assert_eq!(event.kind, ReliabilityKind::SystemCrash);
        assert_eq!(event.source_record_id, 1620);
        assert!(detail(&event, "Bugcheck code").is_some_and(|c| c.starts_with("0x00000133")));
        assert_eq!(detail(&event, "Dump path"), Some(r"C:\Windows\MEMORY.DMP"));
        assert_eq!(
            detail(&event, "Report id"),
            Some("3f2b6c1e-0000-0000-0000-000000000000")
        );
        let aliased = BUGCHECK.replace("Microsoft-Windows-WER-SystemErrorReporting", "BugCheck");
        assert!(SYSTEM.parse(&aliased).is_some());
    }

    #[test]
    fn parses_service_control_manager_failures() {
        let crashed = SYSTEM.parse(SCM_7031).unwrap();
        assert_eq!(crashed.kind, ReliabilityKind::ServiceFailure);
        assert_eq!(
            crashed.app_name,
            "Inventory and Compatibility Appraisal service"
        );
        assert_eq!(
            detail(&crashed, "Recovery action"),
            Some("Restart the service")
        );
        assert_eq!(detail(&crashed, "Recovery delay"), Some("60 seconds"));
        assert_eq!(detail(&crashed, "Times it has stopped"), Some("1"));

        let terminated = SYSTEM
            .parse(
                &SCM_7031
                    .replace(">7031<", ">7034<")
                    .replace("<Data Name='param3'>60000</Data>", ""),
            )
            .unwrap();
        assert_eq!(terminated.kind, ReliabilityKind::ServiceFailure);
        assert_eq!(detail(&terminated, "Recovery delay"), None);

        let not_started = SYSTEM.parse(SCM_7000).unwrap();
        assert_eq!(
            not_started.app_name,
            "Contoso Updater Service (ContosoUpdater1.0)"
        );
        assert_eq!(detail(&not_started, "Error code"), Some("1053"));

        let timeout = SYSTEM
            .parse(&SCM_7000.replace(">7000<", ">7009<").replace(
                "<Data Name='param1'>Contoso Updater Service (ContosoUpdater1.0)</Data><Data Name='param2'>%%1053</Data>",
                "<Data Name='param1'>30000</Data><Data Name='param2'>Contoso Updater Service</Data>",
            ))
            .unwrap();
        assert_eq!(timeout.app_name, "Contoso Updater Service");
        assert_eq!(detail(&timeout, "Start timeout"), Some("30 seconds"));
    }

    #[test]
    fn parses_a_windows_update_failure() {
        let event = SYSTEM.parse(UPDATE_20).unwrap();
        assert_eq!(event.kind, ReliabilityKind::UpdateFailure);
        assert_eq!(event.app_name, "9WZDNCRFJBMP-MICROSOFT.WINDOWSSTORE");
        assert_eq!(detail(&event, "Error code"), Some("0x80073d02"));
        assert_eq!(event.source_record_id, 20_928);
    }

    #[test]
    fn parses_a_windows_error_reporting_summary() {
        let event = APPLICATION.parse(WER).unwrap();
        assert_eq!(event.kind, ReliabilityKind::Crash);
        assert_eq!(event.app_name, "setup.exe");
        assert_eq!(detail(&event, "Problem type"), Some("crashpad_log"));
        assert_eq!(
            detail(&event, "Problem signature"),
            Some("setup.exe, 158.0.4370.61, EdgeInstallerError|msedge, 0x21f")
        );
        assert_eq!(
            detail(&event, "Report path"),
            Some(r"C:\Windows\SystemTemp\msedge_installer.log")
        );
        assert_eq!(
            detail(&event, "Report id"),
            Some("10e8c270-3ab7-4971-9104-8cecea38af4a")
        );

        let kernel = APPLICATION
            .parse(&WER.replace("crashpad_log", "LiveKernelEvent"))
            .unwrap();
        assert_eq!(kernel.kind, ReliabilityKind::SystemCrash);
    }

    #[test]
    fn windows_error_reporting_duplicates_of_other_providers_are_skipped() {
        for covered in ["APPCRASH", "AppHangB1", "BEX", "BEX64", "clr20r3"] {
            assert_eq!(
                APPLICATION.parse(&WER.replace("crashpad_log", covered)),
                None,
                "{covered}"
            );
        }
    }

    #[test]
    fn whea_severity_follows_the_event_level_not_the_id() {
        let corrected = SYSTEM.parse(WHEA_17).unwrap();
        assert_eq!(corrected.kind, ReliabilityKind::HardwareError);
        assert_eq!(detail(&corrected, "Severity"), Some("Corrected"));
        assert_eq!(detail(&corrected, "Component"), Some("PCI Express device"));
        assert_eq!(
            detail(&corrected, "Location"),
            Some("bus 0x0, device 0x1c, function 0x4")
        );
        assert_eq!(detail(&corrected, "Vendor id"), Some("0x8086"));

        let fatal = SYSTEM.parse(WHEA_18).unwrap();
        assert_eq!(detail(&fatal, "Severity"), Some("Fatal"));
        assert_eq!(detail(&fatal, "Component"), Some("Processor core"));
        assert_eq!(detail(&fatal, "Machine check bank"), Some("0x5"));
        assert_eq!(fatal.app_name, "Processor core (APIC id 4)");

        let flipped = SYSTEM
            .parse(&WHEA_18.replace("<Level>2</Level>", "<Level>3</Level>"))
            .unwrap();
        assert_eq!(detail(&flipped, "Severity"), Some("Corrected"));
        assert_eq!(SYSTEM.parse(&WHEA_18.replace("<Level>2</Level>", "")), None);
        assert_eq!(SYSTEM.parse(&WHEA_18.replace(">18<", ">99<")), None);
    }

    #[test]
    fn parses_disk_and_ntfs_errors() {
        let bad_block = SYSTEM.parse(DISK_7).unwrap();
        assert_eq!(bad_block.kind, ReliabilityKind::DiskError);
        assert_eq!(bad_block.app_name, r"\Device\Harddisk1\DR1");
        assert_eq!(detail(&bad_block, "Severity"), Some("Error"));
        assert_eq!(detail(&bad_block, "Device"), Some(r"\Device\Harddisk1\DR1"));

        let retried = SYSTEM.parse(DISK_153).unwrap();
        assert_eq!(detail(&retried, "Severity"), Some("Warning"));
        assert_eq!(retried.source_record_id, 5002);

        let ntfs = SYSTEM.parse(NTFS_55).unwrap();
        assert_eq!(ntfs.app_name, "D:");
        assert_eq!(detail(&ntfs, "Volume"), Some("D:"));
        assert_eq!(detail(&ntfs, "Device"), Some(r"\Device\HarddiskVolume5"));
        assert_eq!(detail(&ntfs, "Severity"), Some("Error"));

        let flush = SYSTEM
            .parse(
                &NTFS_55
                    .replace("Name='Ntfs'", "Name='Microsoft-Windows-Ntfs'")
                    .replace(">55<", ">140<"),
            )
            .unwrap();
        assert_eq!(flush.kind, ReliabilityKind::DiskError);
        assert_eq!(flush.app_name, r"\Device\HarddiskVolume5");
    }

    #[test]
    fn untracked_providers_and_event_ids_are_skipped() {
        assert_eq!(APPLICATION.parse(&CRASH.replace(">1000<", ">1001<")), None);
        assert_eq!(
            APPLICATION.parse(&MSI.replace("MsiInstaller", "Other Provider")),
            None
        );
        assert_eq!(SYSTEM.parse(&SCM_7031.replace(">7031<", ">7001<")), None);
        assert_eq!(SYSTEM.parse(&DISK_7.replace(">7<", ">8<")), None);
        assert_eq!(SYSTEM.parse(CRASH), None);
    }

    #[test]
    fn filter_selects_every_tracked_source_per_channel() {
        for channel in ReliabilityLog::channels() {
            let filter = channel.filter(Some(309_721));
            assert!(filter.ends_with("and EventRecordID > 309721]]"));
            for (provider, id) in channel.tracked {
                assert!(
                    filter.contains(&format!("(Provider[@Name='{provider}'] and EventID={id})"))
                );
            }
            let first = channel.filter(None);
            assert!(!first.contains("EventRecordID"));
            assert!(first.contains("timediff(@SystemTime) <= 2592000000"));
        }
        assert!(APPLICATION
            .filter(None)
            .contains("Provider[@Name='Application Hang']"));
        assert!(!APPLICATION.filter(None).contains("Kernel-Power"));
        assert!(SYSTEM
            .filter(None)
            .contains("(Provider[@Name='disk'] and EventID=153)"));
    }

    #[test]
    fn channels_use_distinct_cursor_sources() {
        let sources: Vec<_> = ReliabilityLog::channels()
            .iter()
            .map(|channel| channel.source())
            .collect();
        assert_eq!(sources[0], PackageSourceKind::Other("reliability".into()));
        assert_eq!(
            sources[1],
            PackageSourceKind::Other("reliability-system".into())
        );
    }

    const MINUTE: i64 = 60_000;
    const HOUR: i64 = 60 * MINUTE;
    const T0: i64 = 1_800_000_000_000;

    fn whea_record(record_id: u64, ts: i64, fatal: bool) -> Record {
        let mut details = BTreeMap::new();
        details.insert(
            "Severity".to_string(),
            if fatal { "Fatal" } else { "Corrected" }.to_string(),
        );
        Record {
            event: ReliabilityEvent {
                kind: ReliabilityKind::HardwareError,
                app_name: "PCI Express device (bus 0x0, device 0x1c, function 0x4)".into(),
                app_identity_id: None,
                exe_path: None,
                app_version: None,
                ts_unix_ms: ts,
                source_record_id: record_id,
                provider: "Microsoft-Windows-WHEA-Logger".into(),
                message: None,
                details,
            },
            event_id: if fatal { 18 } else { 17 },
        }
    }

    fn plain_record(record_id: u64, ts: i64) -> Record {
        let mut record = whea_record(record_id, ts, false);
        record.event.kind = ReliabilityKind::Crash;
        record.event.details.clear();
        record
    }

    #[test]
    fn an_identical_batch_collapses_into_one_record_with_occurrences() {
        let mut coalescer = Coalescer::default();
        let batch = vec![
            whea_record(10, T0, false),
            whea_record(11, T0 + MINUTE, false),
            whea_record(12, T0 + 2 * MINUTE, false),
        ];
        let out = coalescer.admit(batch, T0 + 3 * MINUTE);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].source_record_id, 10);
        assert_eq!(detail(&out[0], "Occurrences"), Some("3"));
        assert!(detail(&out[0], "First seen").is_some_and(|v| v.starts_with("2027-")));
        assert_ne!(detail(&out[0], "First seen"), detail(&out[0], "Last seen"));
    }

    #[test]
    fn identical_records_further_apart_than_the_window_stay_separate_within_a_batch() {
        let mut coalescer = Coalescer::default();
        let out = coalescer.admit(
            vec![
                whea_record(10, T0, true),
                whea_record(11, T0 + 11 * MINUTE, true),
            ],
            T0 + 12 * MINUTE,
        );
        assert_eq!(out.len(), 2);
        assert_eq!(detail(&out[0], "Occurrences"), None);
    }

    #[test]
    fn a_repeat_within_an_hour_is_dropped_across_polls() {
        let mut coalescer = Coalescer::default();
        assert_eq!(
            coalescer.admit(vec![whea_record(10, T0, false)], T0).len(),
            1
        );
        let soon = T0 + 30 * MINUTE;
        assert!(coalescer
            .admit(vec![whea_record(11, soon, false)], soon)
            .is_empty());
        let later = T0 + 90 * MINUTE;
        assert_eq!(
            coalescer
                .admit(vec![whea_record(12, later, false)], later)
                .len(),
            1
        );
    }

    #[test]
    fn an_entry_from_a_clock_that_was_ahead_does_not_suppress_later_records() {
        let mut coalescer = Coalescer::default();
        let ahead = T0 + 5 * HOUR;
        coalescer.admit(vec![whea_record(10, ahead, false)], ahead);
        let mut admitted = |id, ts| coalescer.admit(vec![whea_record(id, ts, false)], ts).len();
        assert_eq!(admitted(11, T0), 1);
        assert_eq!(admitted(12, T0 + MINUTE), 0, "still a repeat of this one");
    }

    #[test]
    fn fatal_records_are_never_suppressed() {
        let mut coalescer = Coalescer::default();
        assert_eq!(
            coalescer.admit(vec![whea_record(10, T0, true)], T0).len(),
            1
        );
        let soon = T0 + 5 * MINUTE;
        assert_eq!(
            coalescer
                .admit(vec![whea_record(11, soon, true)], soon)
                .len(),
            1
        );
    }

    #[test]
    fn other_records_pass_through_untouched() {
        let mut coalescer = Coalescer::default();
        let out = coalescer.admit(
            vec![
                plain_record(1, T0),
                plain_record(2, T0),
                plain_record(3, T0),
            ],
            T0,
        );
        assert_eq!(out.len(), 3);
        assert!(out.iter().all(|event| event.details.is_empty()));
        assert_eq!(coalescer, Coalescer::default());
    }

    #[test]
    fn entries_older_than_a_day_are_pruned_and_state_round_trips() {
        let mut coalescer = Coalescer::default();
        coalescer.admit(vec![whea_record(10, T0, false)], T0);
        let restored = Coalescer::deserialize(&coalescer.serialize());
        assert_eq!(restored, coalescer);
        assert_eq!(
            Coalescer::deserialize("garbage\nx\ty\n"),
            Coalescer::default()
        );

        let mut restored = restored;
        restored.admit(Vec::new(), T0 + 25 * HOUR);
        assert_eq!(restored, Coalescer::default());
    }

    #[test]
    fn only_the_newest_noisy_records_are_kept_when_a_device_floods() {
        let newest_first: Vec<_> = (0..250u64)
            .rev()
            .map(|id| whea_record(id, T0 + id as i64, false))
            .chain([plain_record(1000, T0)])
            .collect();
        let kept = cap_noisy(newest_first, 200);
        assert_eq!(kept.len(), 201);
        assert_eq!(kept.iter().filter(|r| r.is_noisy()).count(), 200);
        assert_eq!(kept[0].event.source_record_id, 249);
        assert_eq!(kept[199].event.source_record_id, 50);
        assert_eq!(kept[200].event.source_record_id, 1000);
    }

    #[test]
    #[ignore = "reads the live Application and System event logs"]
    fn reads_the_live_logs_unelevated() {
        for channel in ReliabilityLog::channels() {
            assert_eq!(channel.status().availability, SourceAvailability::Available);
            let records = channel.read_after(None).expect("query the event log");
            assert!(records
                .windows(2)
                .all(|pair| pair[0].event.source_record_id < pair[1].event.source_record_id));
        }
    }
}
