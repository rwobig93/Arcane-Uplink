//! MSI installer log enrichment: subscribes to the `MsiInstaller` provider in
//! the `Application` event log and correlates its events to registry-diff
//! [`InstallEvent`]s, upgrading their precision/timestamp to the log's exact
//! time and turning installer failures (e.g. 1603) into
//! [`InstallEventKind::Failed`].
//!
//! `MsiInstaller` uses the legacy (pre-manifest) Event Log API: its message
//! template fills positional `%1`, `%2`, ... placeholders, so rendered events
//! carry unnamed `<Data>` values (see [`super::eventlog::extract_all_data`])
//! rather than the named fields modern manifested providers use. Product
//! name/version extraction here is therefore a best-effort positional read,
//! not a schema guarantee - correlation always falls back to no-op (leaving
//! the registry-diff event alone) rather than guessing wrong.

use std::sync::Mutex;

use uplink_proto::installs::{InstallEventKind, PackageSourceKind, TimestampPrecision};
use uplink_proto::query::UnixMs;

use crate::error::SourceError;

use super::eventlog::{self, EventSubscription, RenderedEvent};

pub const CHANNEL: &str = "Application";
pub const PROVIDER_FILTER: &str = "*[System[Provider[@Name='MsiInstaller'] and (EventID=11707 or EventID=11724 or EventID=1033 or EventID=1034)]]";

/// Install success (11707), removal success (11724), install status (1033,
/// includes failures) and removal status (1034, includes failures).
const EVENT_INSTALL_SUCCESS: u32 = 11707;
const EVENT_REMOVE_SUCCESS: u32 = 11724;
const EVENT_INSTALL_STATUS: u32 = 1033;
const EVENT_REMOVE_STATUS: u32 = 1034;

/// One parsed `MsiInstaller` log entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MsiEvent {
    pub event_id: u32,
    pub ts_unix_ms: UnixMs,
    /// Positional message data, best-effort (see module doc).
    pub data: Vec<String>,
}

impl MsiEvent {
    /// The product name, when the log line's first placeholder holds one
    /// (true for all four event IDs this module watches).
    pub fn product_hint(&self) -> Option<&str> {
        self.data.first().map(String::as_str)
    }

    /// Whether this is a failure status. 1033/1034 report the MSI action's
    /// numeric result as their last placeholder; `0`/`1` mean success (a
    /// second attempt after a reboot prompt), anything else is a Windows
    /// Installer error code (1603 = fatal error during installation, the
    /// example the plan calls out).
    pub fn failure_code(&self) -> Option<&str> {
        if self.event_id != EVENT_INSTALL_STATUS && self.event_id != EVENT_REMOVE_STATUS {
            return None;
        }
        let code = self.data.last()?.trim();
        (!code.is_empty() && code != "0" && code != "1").then_some(code)
    }
}

/// Parses one rendered `MsiInstaller` event.
pub fn parse_msi_event(event: &RenderedEvent) -> Option<MsiEvent> {
    let event_id = eventlog::extract_event_id(&event.xml)?;
    if ![
        EVENT_INSTALL_SUCCESS,
        EVENT_REMOVE_SUCCESS,
        EVENT_INSTALL_STATUS,
        EVENT_REMOVE_STATUS,
    ]
    .contains(&event_id)
    {
        return None;
    }
    let ts_unix_ms = eventlog::extract_time_created_unix_ms(&event.xml)?;
    let data = eventlog::extract_all_data(&event.xml);
    Some(MsiEvent {
        event_id,
        ts_unix_ms,
        data,
    })
}

/// Upgrades registry-diff `diff_events` with matching `msi_events` seen
/// within `window_ms` of the diff event's timestamp: the exact log time and
/// `PackageSourceKind::Msi` replace the detected/approximate timestamp, and a
/// status event reporting a nonzero code turns the event into
/// [`InstallEventKind::Failed`]. A log entry whose product name equals the
/// package name wins over a closer one that only contains it (or is
/// contained in it), so a sibling product's entry cannot claim the event.
/// Events with no match are returned unchanged. Pure and side-effect free so
/// it is unit-testable without a live log.
pub fn correlate(
    mut diff_events: Vec<uplink_proto::installs::InstallEvent>,
    msi_events: &[MsiEvent],
    window_ms: i64,
) -> Vec<uplink_proto::installs::InstallEvent> {
    for diff_event in &mut diff_events {
        let name = diff_event.package.name.trim().to_ascii_lowercase();
        let best = msi_events
            .iter()
            .filter(|msi| (msi.ts_unix_ms - diff_event.ts_unix_ms).abs() <= window_ms)
            .filter_map(|msi| {
                let hint = msi.product_hint()?.trim().to_ascii_lowercase();
                let rank = if hint == name {
                    0
                } else if hint.contains(&name) || name.contains(&hint) {
                    1
                } else {
                    return None;
                };
                Some((rank, msi))
            })
            .min_by_key(|(rank, msi)| (*rank, (msi.ts_unix_ms - diff_event.ts_unix_ms).abs()))
            .map(|(_, msi)| msi);

        let Some(msi) = best else { continue };
        diff_event.ts_unix_ms = msi.ts_unix_ms;
        diff_event.precision = TimestampPrecision::Exact;
        diff_event.detected_by = PackageSourceKind::Msi;
        if let Some(code) = msi.failure_code() {
            diff_event.kind = InstallEventKind::Failed {
                reason: format!("MSI installer error {code}"),
            };
        }
    }
    diff_events
}

/// Live `MsiInstaller` watcher: an [`EventSubscription`] plus a buffer of
/// parsed [`MsiEvent`]s drained by the backend on each diff cycle.
pub struct MsiLogWatcher {
    _subscription: EventSubscription,
    receiver: Mutex<std::sync::mpsc::Receiver<RenderedEvent>>,
    /// Recent events read once at construction (see [`Self::start`]), so the
    /// very first diff cycle after startup can already correlate against
    /// installs that completed moments before the subscription came up.
    backlog: Mutex<Vec<MsiEvent>>,
}

impl MsiLogWatcher {
    pub fn start() -> Result<Self, SourceError> {
        let (subscription, receiver) = EventSubscription::start(CHANNEL, Some(PROVIDER_FILTER))?;
        let backlog = eventlog::query_recent(CHANNEL, Some(PROVIDER_FILTER), 50)
            .unwrap_or_default()
            .iter()
            .filter_map(parse_msi_event)
            .collect();
        Ok(Self {
            _subscription: subscription,
            receiver: Mutex::new(receiver),
            backlog: Mutex::new(backlog),
        })
    }

    /// Non-blocking drain of every event received since the last call
    /// (including the startup backlog, the first time it's called).
    pub fn drain(&self) -> Vec<MsiEvent> {
        let mut events =
            std::mem::take(&mut *self.backlog.lock().expect("msi log backlog poisoned"));
        let receiver = self.receiver.lock().expect("msi log receiver poisoned");
        events.extend(
            std::iter::from_fn(|| receiver.try_recv().ok())
                .filter_map(|event| parse_msi_event(&event)),
        );
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_proto::installs::{InstallEvent, PackageKey, PackageRecord};

    fn xml(event_id: u32, time: &str, data: &[&str]) -> RenderedEvent {
        let data_xml: String = data.iter().map(|d| format!("<Data>{d}</Data>")).collect();
        RenderedEvent {
            xml: format!(
                r#"<Event><System><EventID>{event_id}</EventID><TimeCreated SystemTime="{time}"/></System><EventData>{data_xml}</EventData></Event>"#
            ),
        }
    }

    fn diff_event(name: &str, ts_unix_ms: i64) -> InstallEvent {
        InstallEvent {
            package: PackageRecord::new(
                PackageKey::name_publisher(name, None),
                name,
                PackageSourceKind::WindowsRegistry,
            ),
            kind: InstallEventKind::Installed,
            ts_unix_ms,
            precision: TimestampPrecision::Detected,
            detected_by: PackageSourceKind::WindowsRegistry,
        }
    }

    #[test]
    fn parses_install_success_event() {
        let event = xml(11707, "2024-03-05T10:00:00.0000000Z", &["My App", "1.2.3"]);
        let parsed = parse_msi_event(&event).unwrap();
        assert_eq!(parsed.event_id, 11707);
        assert_eq!(parsed.product_hint(), Some("My App"));
        assert_eq!(parsed.failure_code(), None);
    }

    #[test]
    fn detects_failure_code_on_status_events() {
        let event = xml(1033, "2024-03-05T10:00:00.0000000Z", &["My App", "1603"]);
        let parsed = parse_msi_event(&event).unwrap();
        assert_eq!(parsed.failure_code(), Some("1603"));
    }

    #[test]
    fn success_status_codes_are_not_failures() {
        for code in ["0", "1"] {
            let event = xml(1033, "2024-03-05T10:00:00.0000000Z", &["My App", code]);
            assert_eq!(parse_msi_event(&event).unwrap().failure_code(), None);
        }
    }

    #[test]
    fn unrelated_event_ids_are_ignored() {
        let event = xml(9999, "2024-03-05T10:00:00.0000000Z", &["My App"]);
        assert!(parse_msi_event(&event).is_none());
    }

    #[test]
    fn correlate_upgrades_matching_event_precision_and_source() {
        let diff = vec![diff_event("My App", 1_000)];
        let msi = vec![MsiEvent {
            event_id: EVENT_INSTALL_SUCCESS,
            ts_unix_ms: 1_200,
            data: vec!["My App".into()],
        }];
        let result = correlate(diff, &msi, 5_000);
        assert_eq!(result[0].ts_unix_ms, 1_200);
        assert_eq!(result[0].precision, TimestampPrecision::Exact);
        assert_eq!(result[0].detected_by, PackageSourceKind::Msi);
        assert_eq!(result[0].kind, InstallEventKind::Installed);
    }

    #[test]
    fn correlate_marks_failure_from_status_event() {
        let diff = vec![diff_event("My App", 1_000)];
        let msi = vec![MsiEvent {
            event_id: EVENT_INSTALL_STATUS,
            ts_unix_ms: 1_100,
            data: vec!["My App".into(), "1603".into()],
        }];
        let result = correlate(diff, &msi, 5_000);
        assert_eq!(
            result[0].kind,
            InstallEventKind::Failed {
                reason: "MSI installer error 1603".into()
            }
        );
    }

    #[test]
    fn correlate_prefers_an_exact_product_name_over_a_closer_substring_match() {
        let diff = vec![diff_event("My App", 1_000)];
        let msi = vec![
            MsiEvent {
                event_id: EVENT_INSTALL_STATUS,
                ts_unix_ms: 1_010,
                data: vec!["My App Helper".into(), "1603".into()],
            },
            MsiEvent {
                event_id: EVENT_INSTALL_SUCCESS,
                ts_unix_ms: 1_900,
                data: vec!["my app".into()],
            },
        ];
        let result = correlate(diff, &msi, 5_000);
        assert_eq!(result[0].ts_unix_ms, 1_900);
        assert_eq!(result[0].kind, InstallEventKind::Installed);
    }

    #[test]
    fn correlate_ignores_events_outside_the_window_or_with_no_name_match() {
        let diff = vec![diff_event("My App", 1_000)];
        let too_far = vec![MsiEvent {
            event_id: EVENT_INSTALL_SUCCESS,
            ts_unix_ms: 100_000,
            data: vec!["My App".into()],
        }];
        assert_eq!(
            correlate(diff.clone(), &too_far, 5_000)[0].detected_by,
            PackageSourceKind::WindowsRegistry
        );

        let wrong_name = vec![MsiEvent {
            event_id: EVENT_INSTALL_SUCCESS,
            ts_unix_ms: 1_100,
            data: vec!["Totally Different App".into()],
        }];
        assert_eq!(
            correlate(diff, &wrong_name, 5_000)[0].detected_by,
            PackageSourceKind::WindowsRegistry
        );
    }
}
