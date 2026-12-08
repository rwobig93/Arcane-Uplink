//! Application reliability records - crashes, hangs and installer failures -
//! read from the Windows `Application` event log with `EvtQuery`, which works
//! unelevated. `Win32_ReliabilityRecords` (Reliability Monitor's WMI view)
//! was not used: it needs COM/WMI and non-admin access to it is not reliable.
//!
//! Tracked providers and event ids:
//!
//! - `Application Error` 1000 - crash (named `EventData`)
//! - `Application Hang` 1002 - hang (named `EventData`)
//! - `.NET Runtime` 1026 - unhandled managed exception (positional text)
//! - `MsiInstaller` 11708 - installation failed (positional text)
//!
//! [`ReliabilityLog::parse`] is pure; [`ReliabilityLog::read_after`] and
//! [`ReliabilityLog::status`] touch the live log.

use std::collections::BTreeMap;

use uplink_core::identity::AppIdentity;
use uplink_proto::installs::{
    PackageSourceKind, ReliabilityEvent, ReliabilityKind, SourceAvailability, SourceStatus,
};

use super::eventlog::{
    self, extract_all_data, extract_event_id, extract_named_data, extract_provider,
    extract_record_id, extract_time_created_unix_ms,
};
use crate::error::SourceError;

const CHANNEL: &str = "Application";
/// Records read per call; a first read takes the newest ones.
const MAX_PER_READ: usize = 500;
const TRACKED: &[(&str, u32, ReliabilityKind)] = &[
    ("Application Error", 1000, ReliabilityKind::Crash),
    ("Application Hang", 1002, ReliabilityKind::Hang),
    (".NET Runtime", 1026, ReliabilityKind::Crash),
    ("MsiInstaller", 11708, ReliabilityKind::InstallFailure),
];

/// The Application log as a reliability record source.
pub struct ReliabilityLog;

impl ReliabilityLog {
    /// Source label for the capability entry and the `EventRecordID` cursor.
    pub fn source() -> PackageSourceKind {
        PackageSourceKind::Other("reliability".into())
    }

    /// XPath selecting every tracked provider/id, after `after_record_id`.
    pub fn filter(after_record_id: Option<u64>) -> String {
        let tracked = TRACKED
            .iter()
            .map(|(provider, id, _)| format!("(Provider[@Name='{provider}'] and EventID={id})"))
            .collect::<Vec<_>>()
            .join(" or ");
        match after_record_id {
            Some(after) => format!("*[System[({tracked}) and EventRecordID > {after}]]"),
            None => format!("*[System[{tracked}]]"),
        }
    }

    /// Parses one rendered event; `None` for untracked or malformed records.
    pub fn parse(xml: &str) -> Option<ReliabilityEvent> {
        let provider = extract_provider(xml)?;
        let event_id = extract_event_id(xml)?;
        let kind = TRACKED
            .iter()
            .find(|(name, id, _)| *name == provider && *id == event_id)
            .map(|(_, _, kind)| *kind)?;
        let named = |name: &str| extract_named_data(xml, name).filter(|v| !v.trim().is_empty());
        let (app_name, exe_path, app_version, message) = match event_id {
            1000 => {
                let module = named("ModuleName");
                let message = named("ExceptionCode").map(|code| match &module {
                    Some(module) => format!("exception 0x{code} in {module}"),
                    None => format!("exception 0x{code}"),
                });
                (
                    named("AppName")?,
                    named("AppPath"),
                    named("AppVersion"),
                    message,
                )
            }
            1002 => (
                named("AppName")?,
                named("ExeFileName"),
                named("AppVersion"),
                named("HangType"),
            ),
            _ => {
                let text = extract_all_data(xml).into_iter().next()?.trim().to_string();
                let app_name = if event_id == 1026 {
                    text.lines()
                        .find_map(|line| line.trim().strip_prefix("Application: "))
                } else {
                    text.strip_prefix("Product: ")
                        .and_then(|rest| rest.split(" -- ").next())
                }?
                .trim()
                .to_string();
                (app_name, None, None, Some(text))
            }
        };
        Some(ReliabilityEvent {
            kind,
            app_identity_id: exe_path
                .as_deref()
                .map(|path| AppIdentity::derive_id(path, None, None)),
            app_name,
            exe_path,
            app_version,
            ts_unix_ms: extract_time_created_unix_ms(xml)?,
            source_record_id: extract_record_id(xml)?,
            provider,
            message,
            details: BTreeMap::new(),
        })
    }

    /// Tracked records after `after_record_id`, oldest first. Blocking.
    pub fn read_after(after_record_id: Option<u64>) -> Result<Vec<ReliabilityEvent>, SourceError> {
        let rendered =
            eventlog::query_recent(CHANNEL, Some(&Self::filter(after_record_id)), MAX_PER_READ)?;
        let mut events: Vec<_> = rendered
            .iter()
            .filter_map(|event| Self::parse(&event.xml))
            .collect();
        events.reverse();
        Ok(events)
    }

    /// Probes the log with one query. Blocking.
    pub fn status() -> SourceStatus {
        let availability = match eventlog::query_recent(CHANNEL, Some(&Self::filter(None)), 1) {
            Ok(_) => SourceAvailability::Available,
            Err(err) => SourceAvailability::Unavailable {
                reason: format!("Application event log is not readable: {err}"),
            },
        };
        SourceStatus {
            source: Self::source(),
            availability,
            live_changes: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CRASH: &str =
        include_str!("../../../tests/fixtures/installs/windows/reliability_application_error.xml");
    const HANG: &str =
        include_str!("../../../tests/fixtures/installs/windows/reliability_application_hang.xml");
    const DOTNET: &str =
        include_str!("../../../tests/fixtures/installs/windows/reliability_dotnet_runtime.xml");
    const MSI: &str =
        include_str!("../../../tests/fixtures/installs/windows/reliability_msi_install_failed.xml");

    #[test]
    fn parses_an_application_error_crash_with_its_identity() {
        let exe = r"C:\Program Files\Alienware\Alienware Command Center\AW.NotificationUtility.exe";
        assert_eq!(
            ReliabilityLog::parse(CRASH),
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
                details: BTreeMap::new(),
            })
        );
    }

    #[test]
    fn parses_an_application_hang() {
        let event = ReliabilityLog::parse(HANG).unwrap();
        assert_eq!(event.kind, ReliabilityKind::Hang);
        assert_eq!(event.app_name, "p4v.exe");
        assert_eq!(
            event.exe_path.as_deref(),
            Some(r"C:\Program Files\Perforce\p4v.exe")
        );
        assert_eq!(event.app_version.as_deref(), Some("2026.2.302.9854"));
        assert_eq!(event.message.as_deref(), Some("Top level window is idle"));
        assert_eq!(event.ts_unix_ms, 1_789_357_797_927);
        assert_eq!(event.source_record_id, 309_311);
        assert!(event.app_identity_id.is_some());
    }

    #[test]
    fn parses_positional_dotnet_and_msi_failures_without_identity() {
        let dotnet = ReliabilityLog::parse(DOTNET).unwrap();
        assert_eq!(dotnet.kind, ReliabilityKind::Crash);
        assert_eq!(dotnet.app_name, "Contoso.Tool.exe");
        assert_eq!((dotnet.exe_path, dotnet.app_identity_id), (None, None));
        assert!(dotnet
            .message
            .as_deref()
            .is_some_and(|text| text.contains("System.InvalidOperationException: boom")));

        let msi = ReliabilityLog::parse(MSI).unwrap();
        assert_eq!(msi.kind, ReliabilityKind::InstallFailure);
        assert_eq!(msi.app_name, "Contoso Tool");
        assert_eq!(msi.provider, "MsiInstaller");
        assert_eq!(msi.source_record_id, 300_002);
        assert_eq!(
            msi.message.as_deref(),
            Some("Product: Contoso Tool -- Installation failed.")
        );
    }

    #[test]
    fn untracked_providers_and_event_ids_are_skipped() {
        assert_eq!(
            ReliabilityLog::parse(&CRASH.replace(">1000<", ">1001<")),
            None
        );
        assert_eq!(
            ReliabilityLog::parse(&MSI.replace("MsiInstaller", "Other Provider")),
            None
        );
    }

    #[test]
    fn filter_selects_every_tracked_source_after_the_cursor() {
        let filter = ReliabilityLog::filter(Some(309_721));
        assert!(filter.ends_with("and EventRecordID > 309721]]"));
        for (provider, id, _) in TRACKED {
            assert!(filter.contains(&format!("(Provider[@Name='{provider}'] and EventID={id})")));
        }
        assert!(!ReliabilityLog::filter(None).contains("EventRecordID"));
    }

    #[test]
    #[ignore = "reads the live Application event log"]
    fn reads_the_live_application_log_unelevated() {
        assert_eq!(
            ReliabilityLog::status().availability,
            SourceAvailability::Available
        );
        let events = ReliabilityLog::read_after(None).expect("query the Application log");
        assert!(events
            .windows(2)
            .all(|pair| pair[0].source_record_id < pair[1].source_record_id));
    }
}
