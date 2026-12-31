//! MSI installer log enrichment: subscribes to the `MsiInstaller` provider in
//! the `Application` event log and correlates its events to registry-diff
//! [`InstallEvent`]s, upgrading their precision/timestamp to the log's exact
//! time and turning installer failures (e.g. 1603) into
//! [`InstallEventKind::Failed`].
//!
//! `MsiInstaller` uses the legacy (pre-manifest) Event Log API: its message
//! template fills positional `%1`, `%2`, ... placeholders, so rendered events
//! carry unnamed `<Data>` values (see [`super::eventlog::extract_all_data`])
//! rather than the named fields modern manifested providers use:
//!
//! - 1033/1034 (install/removal status): `product, version, language, status,
//!   manufacturer, (NULL)`
//! - 11707/11724 (install/removal success): one message,
//!   `Product: <name> -- <text>`, then `(NULL)` padding
//!
//! Each also carries `<Binary>` data that starts with the braced product code.
//! Correlation always falls back to no-op (leaving the registry-diff event
//! alone) rather than guessing wrong.

use parking_lot::Mutex;

use uplink_proto::installs::{InstallEventKind, PackageKey, PackageSourceKind, TimestampPrecision};
use uplink_proto::query::UnixMs;

use crate::error::SourceError;
use crate::installs::common::identity::is_braced_guid;

use super::eventlog::{self, EventSubscription, RenderedEvent};

pub const CHANNEL: &str = "Application";
pub const PROVIDER_FILTER: &str = "*[System[Provider[@Name='MsiInstaller'] and (EventID=11707 or EventID=11724 or EventID=1033 or EventID=1034)]]";

/// Install success (11707), removal success (11724), install status (1033,
/// includes failures) and removal status (1034, includes failures).
const EVENT_INSTALL_SUCCESS: u32 = 11707;
const EVENT_REMOVE_SUCCESS: u32 = 11724;
const EVENT_INSTALL_STATUS: u32 = 1033;
const EVENT_REMOVE_STATUS: u32 = 1034;

/// Position of the status among the values of a 1033/1034 event.
const STATUS_INDEX: usize = 3;
/// Windows Installer success: done, done with a restart started (1641), done
/// with a restart needed (3010).
const SUCCESS_CODES: [u32; 3] = [0, 1641, 3010];
/// Length of a braced GUID.
const PRODUCT_CODE_LEN: usize = 38;

/// Splits the `Product: <name> -- <text>` message of the 117xx events.
pub(super) fn split_product_message(message: &str) -> Option<(&str, Option<&str>)> {
    let rest = message.trim().strip_prefix("Product: ")?;
    Some(match rest.split_once(" -- ") {
        Some((product, text)) => (product, Some(text)),
        None => (rest, None),
    })
}

/// One parsed `MsiInstaller` log entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MsiEvent {
    pub event_id: u32,
    pub ts_unix_ms: UnixMs,
    /// Positional message data (see module doc).
    pub data: Vec<String>,
    /// Braced product code from the event's binary data.
    pub product_code: Option<String>,
}

impl MsiEvent {
    /// The product name the log line holds, if it can be read. The 117xx
    /// message is localised, so it has none on a non-English system.
    pub fn product_hint(&self) -> Option<&str> {
        let first = self.data.first()?;
        let name = match self.event_id {
            EVENT_INSTALL_SUCCESS | EVENT_REMOVE_SUCCESS => split_product_message(first)?.0,
            _ => first,
        };
        Some(name.trim()).filter(|name| !name.is_empty())
    }

    /// The result of the action a status event (1033/1034) reports.
    pub fn status(&self) -> Option<u32> {
        if self.event_id != EVENT_INSTALL_STATUS && self.event_id != EVENT_REMOVE_STATUS {
            return None;
        }
        self.data.get(STATUS_INDEX)?.trim().parse().ok()
    }

    /// The Windows Installer error code of a failed install (1033 only).
    pub fn failure_code(&self) -> Option<u32> {
        self.status()
            .filter(|code| self.event_id == EVENT_INSTALL_STATUS && !SUCCESS_CODES.contains(code))
    }

    /// Whether this entry reports an install that worked.
    fn reports_install_success(&self) -> bool {
        match self.event_id {
            EVENT_INSTALL_SUCCESS => true,
            EVENT_INSTALL_STATUS => self
                .status()
                .is_some_and(|code| SUCCESS_CODES.contains(&code)),
            _ => false,
        }
    }

    /// How well this entry fits a package, lowest best: the same product
    /// code, the same name, an overlapping name. A different product code than
    /// an MSI-keyed package is no match, whatever the names say.
    fn match_rank(&self, key: &PackageKey, name: &str) -> Option<u8> {
        if let Some(code) = &self.product_code {
            if key.0.starts_with("msi:") {
                return (PackageKey::product_code(code) == *key).then_some(0);
            }
        }
        let hint = self.product_hint()?.to_ascii_lowercase();
        if hint == name {
            Some(1)
        } else {
            (hint.contains(name) || name.contains(&hint)).then_some(2)
        }
    }
}

/// The braced product code at the start of an event's hex `<Binary>` data.
fn product_code_from_binary(hex: &str) -> Option<String> {
    let bytes = hex
        .get(..PRODUCT_CODE_LEN * 2)?
        .as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    String::from_utf8(bytes)
        .ok()
        .filter(|code| is_braced_guid(code))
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
    let product_code = eventlog::extract_binary(&event.xml)
        .as_deref()
        .and_then(product_code_from_binary);
    Some(MsiEvent {
        event_id,
        ts_unix_ms,
        data,
        product_code,
    })
}

/// Upgrades registry-diff `diff_events` with matching `msi_events` seen
/// within `window_ms` of the diff event's timestamp: the exact log time and
/// `PackageSourceKind::Msi` replace the detected/approximate timestamp. An
/// install or update whose product reports only a failed status becomes
/// [`InstallEventKind::Failed`]; a success in the window wins over a failure,
/// and a removal keeps its kind. Only the best-ranked entries count (see
/// [`MsiEvent::match_rank`]), so a sibling product's entry cannot claim the
/// event. Events with no match are returned unchanged. Pure and side-effect
/// free so it is unit-testable without a live log.
pub fn correlate(
    mut diff_events: Vec<uplink_proto::installs::InstallEvent>,
    msi_events: &[MsiEvent],
    window_ms: i64,
) -> Vec<uplink_proto::installs::InstallEvent> {
    for diff_event in &mut diff_events {
        let name = diff_event.package.name.trim().to_ascii_lowercase();
        let ranked: Vec<(u8, &MsiEvent)> = msi_events
            .iter()
            .filter(|msi| (msi.ts_unix_ms - diff_event.ts_unix_ms).abs() <= window_ms)
            .filter_map(|msi| Some((msi.match_rank(&diff_event.package.key, &name)?, msi)))
            .collect();
        let Some(best_rank) = ranked.iter().map(|(rank, _)| *rank).min() else {
            continue;
        };
        let mut matches: Vec<&MsiEvent> = ranked
            .into_iter()
            .filter_map(|(rank, msi)| (rank == best_rank).then_some(msi))
            .collect();
        matches.sort_by_key(|msi| (msi.ts_unix_ms - diff_event.ts_unix_ms).abs());

        let installing = matches!(
            diff_event.kind,
            InstallEventKind::Installed | InstallEventKind::Updated { .. }
        );
        let success = matches
            .iter()
            .find(|msi| installing && msi.reports_install_success());
        let failure = matches
            .iter()
            .find_map(|msi| Some((*msi, msi.failure_code()?)))
            .filter(|_| installing && success.is_none());

        let Some(source) = failure
            .map(|(msi, _)| msi)
            .or_else(|| success.copied())
            .or_else(|| matches.first().copied())
        else {
            continue;
        };
        diff_event.ts_unix_ms = source.ts_unix_ms;
        diff_event.precision = TimestampPrecision::Exact;
        diff_event.detected_by = PackageSourceKind::Msi;
        if let Some((_, code)) = failure {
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
        let mut events = std::mem::take(&mut *self.backlog.lock());
        let receiver = self.receiver.lock();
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
    use uplink_proto::installs::{InstallEvent, PackageRecord};

    macro_rules! fixture {
        ($name:literal) => {
            include_str!(concat!(
                "../../../tests/fixtures/installs/windows/msi_",
                $name,
                ".xml"
            ))
        };
    }

    const STATUS_SUCCESS: &str = fixture!("install_status_success");
    const STATUS_1605: &str = fixture!("install_status_1605");
    const REMOVE_SUCCESS: &str = fixture!("remove_status_success");
    const SUCCESS_11707: &str = fixture!("install_success_11707");

    const CODE: &str = "{11111111-2222-3333-4444-555555555555}";
    /// The time every fixture carries.
    const T: UnixMs = 1_789_114_530_500;

    fn parse(xml: &str) -> MsiEvent {
        parse_msi_event(&RenderedEvent { xml: xml.into() }).unwrap()
    }

    fn with_status(status: &str) -> MsiEvent {
        parse(&STATUS_SUCCESS.replace("<Data>0</Data>", &format!("<Data>{status}</Data>")))
    }

    fn change(key: PackageKey, name: &str, kind: InstallEventKind) -> InstallEvent {
        InstallEvent {
            package: PackageRecord::new(key, name, PackageSourceKind::WindowsRegistry),
            kind,
            ts_unix_ms: T - 200,
            precision: TimestampPrecision::Detected,
            detected_by: PackageSourceKind::WindowsRegistry,
        }
    }

    fn installed() -> InstallEvent {
        change(
            PackageKey::product_code(CODE),
            "Contoso Tool",
            InstallEventKind::Installed,
        )
    }

    fn updated() -> InstallEvent {
        change(
            PackageKey::name_publisher("Contoso Tool", None),
            "Contoso Tool",
            InstallEventKind::Updated {
                from_version: Some("1.0.0".into()),
            },
        )
    }

    fn run(event: InstallEvent, msi: &[MsiEvent]) -> InstallEvent {
        correlate(vec![event], msi, 5_000).remove(0)
    }

    fn failed(code: u32) -> InstallEventKind {
        InstallEventKind::Failed {
            reason: format!("MSI installer error {code}"),
        }
    }

    #[test]
    fn parses_the_status_and_product_code_of_real_events() {
        let status = parse(STATUS_1605);
        assert_eq!(status.event_id, 1033);
        assert_eq!(status.ts_unix_ms, T);
        assert_eq!(status.product_hint(), Some("Contoso Tool"));
        assert_eq!(status.product_code.as_deref(), Some(CODE));
        assert_eq!(status.status(), Some(1605));

        let success = parse(SUCCESS_11707);
        assert_eq!(success.product_hint(), Some("Contoso Tool"));
        assert_eq!(success.product_code.as_deref(), Some(CODE));
        assert_eq!(success.status(), None);

        assert_eq!(parse(REMOVE_SUCCESS).status(), Some(0));
    }

    #[test]
    fn a_success_status_keeps_installs_and_updates() {
        for event in [installed(), updated()] {
            let result = run(event.clone(), &[parse(STATUS_SUCCESS)]);
            assert_eq!(result.kind, event.kind);
            assert_eq!(result.ts_unix_ms, T);
            assert_eq!(result.precision, TimestampPrecision::Exact);
            assert_eq!(result.detected_by, PackageSourceKind::Msi);
        }
    }

    #[test]
    fn an_error_status_marks_the_install_as_failed() {
        assert_eq!(run(installed(), &[with_status("1603")]).kind, failed(1603));
        assert_eq!(run(updated(), &[parse(STATUS_1605)]).kind, failed(1605));
    }

    #[test]
    fn restart_codes_and_unreadable_statuses_are_no_failure() {
        for status in ["1641", "3010", "(NULL)", "", "-1"] {
            assert_eq!(
                run(installed(), &[with_status(status)]).kind,
                InstallEventKind::Installed,
                "status {status:?}"
            );
        }
    }

    #[test]
    fn a_removal_is_never_turned_into_a_failure() {
        let mut removed = installed();
        removed.kind = InstallEventKind::Uninstalled;
        let failed_removal = parse(&REMOVE_SUCCESS.replace("<Data>0</Data>", "<Data>1603</Data>"));
        for msi in [parse(REMOVE_SUCCESS), failed_removal, with_status("1603")] {
            let result = run(removed.clone(), &[msi]);
            assert_eq!(result.kind, InstallEventKind::Uninstalled);
            assert_eq!(result.detected_by, PackageSourceKind::Msi);
        }
    }

    #[test]
    fn a_success_in_the_window_wins_over_a_failure() {
        let mut failure = with_status("1603");
        failure.ts_unix_ms = T - 200;
        for success in [parse(STATUS_SUCCESS), parse(SUCCESS_11707)] {
            let result = run(installed(), &[failure.clone(), success]);
            assert_eq!(result.kind, InstallEventKind::Installed);
            assert_eq!(result.ts_unix_ms, T);
        }
    }

    #[test]
    fn another_product_code_does_not_match_an_overlapping_name() {
        let sibling = installed();
        let other = change(
            PackageKey::product_code("{99999999-2222-3333-4444-555555555555}"),
            "Contoso Tool Helper",
            InstallEventKind::Installed,
        );
        let result = run(other.clone(), &[with_status("1603")]);
        assert_eq!(result, other);
        assert_eq!(run(sibling, &[with_status("1603")]).kind, failed(1603));
    }

    #[test]
    fn the_product_code_matches_when_the_name_cannot_be_read() {
        let localised = parse(&SUCCESS_11707.replace("Product: ", "Produkt: "));
        assert_eq!(localised.product_hint(), None);
        assert_eq!(
            run(installed(), &[localised]).detected_by,
            PackageSourceKind::Msi
        );
    }

    #[test]
    fn an_exact_product_name_wins_over_a_closer_overlapping_one() {
        let mut helper = with_status("1603");
        helper.data[0] = "Contoso Tool Helper".into();
        helper.product_code = None;
        helper.ts_unix_ms = T - 200;
        let result = run(updated(), &[helper, parse(STATUS_SUCCESS)]);
        assert_eq!(result.ts_unix_ms, T);
        assert_eq!(result.kind, updated().kind);
    }

    #[test]
    fn events_outside_the_window_or_of_another_name_are_ignored() {
        let mut too_far = parse(STATUS_1605);
        too_far.ts_unix_ms = T + 100_000;
        assert_eq!(run(updated(), &[too_far]), updated());

        let other = change(
            PackageKey::name_publisher("Totally Different App", None),
            "Totally Different App",
            InstallEventKind::Installed,
        );
        assert_eq!(run(other.clone(), &[parse(STATUS_1605)]), other);
    }

    #[test]
    fn unrelated_event_ids_are_ignored() {
        let xml = STATUS_SUCCESS.replace(">1033</EventID>", ">9999</EventID>");
        assert!(parse_msi_event(&RenderedEvent { xml }).is_none());
    }
}
