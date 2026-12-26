use super::*;
use crate::envelope::Request;
use crate::query::test_support::assert_round_trip;

fn record(id: i64, kind: EventKind) -> EventRecord {
    EventRecord {
        id,
        ts_unix_ms: 1_700_000_000_000,
        kind,
        criticality: Criticality::Event,
        title: "Installed".into(),
        summary: "Test App 1.0".into(),
        details: Some("from msi".into()),
        source_ref: Some(SourceRef::InstallPackage {
            key: "msi:abc".into(),
        }),
        dedup_key: Some("install:msi:abc:1.0".into()),
        read: false,
        fields: vec![EventField::new(field::PUBLISHER, "Contoso")],
        path: Some("C:\\Program Files\\Test App".into()),
    }
}

#[test]
fn detail_fields_and_path_round_trip_and_old_payloads_decode_with_defaults() {
    assert_round_trip(&record(1, EventKind::InstallAdded));

    let plain = EventRecord {
        fields: Vec::new(),
        path: None,
        ..record(2, EventKind::InstallAdded)
    };
    assert_round_trip(&plain);
    let bytes = rmp_serde::to_vec_named(&plain).expect("encode");
    assert!(
        !bytes.windows(6).any(|w| w == b"fields") && !bytes.windows(4).any(|w| w == b"path"),
        "empty detail fields are not written"
    );
    let back: EventRecord = rmp_serde::from_slice(&bytes).expect("decode without the new keys");
    assert!(back.fields.is_empty() && back.path.is_none());
}

fn every_kind() -> Vec<EventKind> {
    let mut kinds = EventKind::known();
    kinds.push(EventKind::Other("usb_storage_mounted".into()));
    kinds
}

#[test]
fn every_kind_round_trips_through_messagepack_and_json() {
    for kind in every_kind() {
        assert_round_trip(&kind);
        let json = serde_json::to_string(&kind).expect("json encode");
        assert_eq!(json, format!("\"{}\"", kind.id()));
        let back: EventKind = serde_json::from_str(&json).expect("json decode");
        assert_eq!(back, kind);
    }
}

#[test]
fn kind_ids_are_stable() {
    let expected = [
        (EventKind::NetworkFirstSeen, "network_first_seen"),
        (
            EventKind::NetworkServiceFirstSeen,
            "network_service_first_seen",
        ),
        (EventKind::NetworkThroughput, "network_throughput"),
        (EventKind::InstallAdded, "install_added"),
        (EventKind::InstallUpdated, "install_updated"),
        (EventKind::InstallRemoved, "install_removed"),
        (EventKind::InstallFailed, "install_failed"),
        (EventKind::AgentUpdateAvailable, "agent_update_available"),
        (EventKind::AgentVersionChanged, "agent_version_changed"),
        (EventKind::SystemFileChanged, "system_file_changed"),
        (EventKind::DeviceAdded, "device_added"),
        (EventKind::DeviceRemoved, "device_removed"),
        (
            EventKind::HardwareChanged(HardwareClass::Gpu),
            "hardware_changed.gpu",
        ),
        (
            EventKind::HardwareChanged(HardwareClass::Disk),
            "hardware_changed.disk",
        ),
        (
            EventKind::HardwareChanged(HardwareClass::Nic),
            "hardware_changed.nic",
        ),
        (
            EventKind::HardwareChanged(HardwareClass::Monitor),
            "hardware_changed.monitor",
        ),
        (
            EventKind::HardwareChanged(HardwareClass::Ram),
            "hardware_changed.ram",
        ),
        (EventKind::ReachabilityIncident, "reachability_incident"),
        (EventKind::AgentServiceChanged, "agent_service_changed"),
        (EventKind::EntityAction, "entity_action"),
        (EventKind::Other("custom".into()), "custom"),
    ];
    assert_eq!(expected.len(), every_kind().len());
    for (kind, id) in expected {
        assert_eq!(kind.id(), id);
        assert_eq!(EventKind::from_id(id), kind);
    }
    assert_eq!(
        EventKind::from_id("hardware_changed.fpga"),
        EventKind::Other("hardware_changed.fpga".into())
    );
    assert_eq!(
        EventKind::from_id(&EventKind::Other("device_added".into()).id()),
        EventKind::DeviceAdded
    );
}

#[test]
fn missing_service_kind_defaults_to_log() {
    let kind = EventKind::from_id("agent_service_changed");
    assert_eq!(
        KindSetting::default_for(&kind),
        KindSetting::new(true, Criticality::Log)
    );
}

/// Settings saved before the kind existed carry no entry for it; the
/// kind then follows its default, unread but without a notification.
#[test]
fn settings_without_the_entity_action_kind_default_to_event() {
    let mut older = EventSettings::default();
    older.kinds.remove(&EventKind::EntityAction);
    let bytes = rmp_serde::to_vec_named(&older).unwrap();
    let decoded: EventSettings = rmp_serde::from_slice(&bytes).unwrap();
    assert_eq!(
        decoded.effective(&EventKind::EntityAction),
        KindSetting::new(true, Criticality::Event)
    );
    assert_eq!(EventKind::from_id("entity_action"), EventKind::EntityAction);
}

#[test]
fn default_table_matches_the_documented_kinds() {
    let settings = EventSettings::default();
    assert_eq!(settings.schema_version, EVENT_SETTINGS_SCHEMA);
    assert_eq!(settings.kinds.len(), EventKind::known().len());
    assert!(!EventKind::known().iter().any(|k| k.id() == "alert_fired"));
    assert_eq!(EVENT_SETTINGS_SCHEMA, 3);
    for kind in EventKind::known() {
        let expected = if matches!(
            kind,
            EventKind::DeviceAdded
                | EventKind::DeviceRemoved
                | EventKind::HardwareChanged(_)
                | EventKind::AgentServiceChanged
        ) {
            Criticality::Log
        } else if kind == EventKind::EntityAction {
            Criticality::Event
        } else {
            Criticality::Notify
        };
        assert_eq!(
            settings.kinds.get(&kind),
            Some(&KindSetting::new(true, expected)),
            "{kind}"
        );
    }
    assert_eq!(settings.system_files, SystemFileWatch::default());
}

#[test]
fn throughput_watch_defaults_converts_and_validates() {
    let mut settings = EventSettings::default();
    let watch = settings.network_throughput;
    assert_eq!(watch.combined, DirectionWatch::new(true, 1000));
    assert_eq!(watch.inbound, DirectionWatch::new(true, 500));
    assert_eq!(watch.outbound, DirectionWatch::new(true, 500));
    assert_eq!(
        watch.bytes_per_sec(ThroughputDirection::Combined),
        125_000_000
    );
    assert_eq!(
        watch.bytes_per_sec(ThroughputDirection::Inbound),
        62_500_000
    );
    assert_eq!(
        watch.bytes_per_sec(ThroughputDirection::Outbound),
        62_500_000
    );
    for bad in [0, 100_001] {
        settings.network_throughput.outbound.threshold_mbps = bad;
        assert_eq!(
            settings.validate(),
            Err(EventSettingsError::ThroughputOutOfRange { mbps: bad })
        );
        settings.network_throughput.outbound.enabled = false;
        assert_eq!(settings.validate(), Ok(()), "disabled direction is ignored");
        settings.network_throughput.outbound.enabled = true;
    }
    for good in [1, 100_000] {
        settings.network_throughput.outbound.threshold_mbps = good;
        assert_eq!(settings.validate(), Ok(()));
    }
}

#[test]
fn legacy_threshold_reads_as_the_combined_threshold() {
    let back: EventSettings =
        serde_json::from_str(r#"{"network_throughput":{"threshold_mbps":500}}"#).expect("decode");
    assert_eq!(
        back.network_throughput.combined,
        DirectionWatch::new(true, 500)
    );
    assert_eq!(
        back.network_throughput.inbound,
        DirectionWatch::new(true, 500)
    );
    let json = serde_json::to_string(&back).expect("encode");
    assert!(json.contains("\"combined\""));
    let again: EventSettings = serde_json::from_str(&json).expect("decode");
    assert_eq!(again, back);
}

#[test]
fn stale_alert_fired_entries_are_dropped_at_decode() {
    let v2 = r#"{"schema_version":2,"kinds":{"alert_fired":{"enabled":true,"criticality":"Event"},"device_added":{"enabled":true,"criticality":"Notify"}}}"#;
    let v1 = r#"{"kinds":{"alert_fired":{"enabled":true,"criticality":"Event"},"device_added":{"enabled":true,"criticality":"Event"}}}"#;
    for json in [v2, v1] {
        let settings: EventSettings = serde_json::from_str(json).expect("decode");
        assert_eq!(settings.kinds.len(), 1, "{json}");
        assert!(!settings
            .kinds
            .contains_key(&EventKind::Other("alert_fired".into())));
    }
}

#[test]
fn current_schema_blob_keeps_its_stored_criticality() {
    let json = r#"{"schema_version":2,"kinds":{"reachability_incident":{"enabled":true,"criticality":"Event"},"device_added":{"enabled":true,"criticality":"Notify"}}}"#;
    let settings: EventSettings = serde_json::from_str(json).expect("decode");
    assert_eq!(
        settings.effective(&EventKind::ReachabilityIncident),
        KindSetting::new(true, Criticality::Event)
    );
    assert_eq!(
        settings.effective(&EventKind::DeviceAdded),
        KindSetting::new(true, Criticality::Notify)
    );
}

#[test]
fn schema_two_settings_copy_the_app_setting_to_the_service_kind() {
    let json = r#"{"schema_version":2,"kinds":{"network_first_seen":{"enabled":false,"criticality":"Alert"}}}"#;
    let settings: EventSettings = serde_json::from_str(json).expect("decode");
    assert_eq!(settings.schema_version, 3);
    let expected = KindSetting::new(false, Criticality::Alert);
    assert_eq!(
        settings.kinds.get(&EventKind::NetworkFirstSeen),
        Some(&expected)
    );
    assert_eq!(
        settings.kinds.get(&EventKind::NetworkServiceFirstSeen),
        Some(&expected)
    );
    assert_eq!(settings.kinds.len(), 2);
}

#[test]
fn schema_one_settings_upgrade_through_both_steps() {
    let json = r#"{"kinds":{"network_first_seen":{"enabled":false,"criticality":"Event"}}}"#;
    let settings: EventSettings = serde_json::from_str(json).expect("decode");
    assert_eq!(settings.schema_version, 3);
    let expected = KindSetting::new(false, Criticality::Notify);
    assert_eq!(
        settings.kinds.get(&EventKind::NetworkFirstSeen),
        Some(&expected)
    );
    assert_eq!(
        settings.kinds.get(&EventKind::NetworkServiceFirstSeen),
        Some(&expected)
    );
}

#[test]
fn schema_three_settings_keep_their_own_service_entry() {
    let json = r#"{"schema_version":3,"kinds":{"network_first_seen":{"enabled":false,"criticality":"Alert"},"network_service_first_seen":{"enabled":true,"criticality":"Log"}}}"#;
    let settings: EventSettings = serde_json::from_str(json).expect("decode");
    assert_eq!(
        settings.kinds.get(&EventKind::NetworkServiceFirstSeen),
        Some(&KindSetting::new(true, Criticality::Log))
    );
    let only_app = r#"{"schema_version":3,"kinds":{"network_first_seen":{"enabled":false,"criticality":"Alert"}}}"#;
    let settings: EventSettings = serde_json::from_str(only_app).expect("decode");
    assert_eq!(settings.kinds.len(), 1);
    assert_eq!(
        settings.effective(&EventKind::NetworkServiceFirstSeen),
        KindSetting::default_for(&EventKind::NetworkServiceFirstSeen)
    );
}

#[test]
fn ignoring_system_processes_is_on_by_default_and_per_kind() {
    let options = EventSettings::default().network_first_seen;
    assert!(options.ignore_system_apps && options.ignore_system_services);
    assert!(options.ignores_system(&EventKind::NetworkFirstSeen));
    assert!(options.ignores_system(&EventKind::NetworkServiceFirstSeen));
    assert!(!options.ignores_system(&EventKind::NetworkThroughput));
    assert!(!NetworkFirstSeenOptions::applies_to(
        &EventKind::NetworkThroughput
    ));

    let mut options = NetworkFirstSeenOptions::default();
    options.set_ignores_system(&EventKind::NetworkServiceFirstSeen, false);
    options.set_ignores_system(&EventKind::InstallAdded, false);
    assert!(options.ignores_system(&EventKind::NetworkFirstSeen));
    assert!(!options.ignores_system(&EventKind::NetworkServiceFirstSeen));
}

#[test]
fn settings_saved_before_the_first_seen_options_decode_with_them_on() {
    let old = r#"{"schema_version":3,"kinds":{},"system_files":{},"network_throughput":{}}"#;
    let settings: EventSettings = serde_json::from_str(old).expect("json");
    assert_eq!(
        settings.network_first_seen,
        NetworkFirstSeenOptions::default()
    );
    let partial: EventSettings =
        serde_json::from_str(r#"{"network_first_seen":{"ignore_system_apps":false}}"#)
            .expect("partial");
    assert!(!partial.network_first_seen.ignore_system_apps);
    assert!(partial.network_first_seen.ignore_system_services);

    let mut changed = EventSettings::default();
    changed.network_first_seen.ignore_system_services = false;
    assert_round_trip(&changed);
    let json = serde_json::to_string(&changed).expect("json encode");
    let back: EventSettings = serde_json::from_str(&json).expect("json decode");
    assert_eq!(back, changed);
}

#[test]
fn settings_saved_before_the_throughput_watch_decode_with_its_default() {
    let back: EventSettings = serde_json::from_str(r#"{"system_files":{}}"#).expect("decode");
    assert_eq!(back.network_throughput, ThroughputWatch::default());
}

#[test]
fn effective_falls_back_to_the_default_for_a_missing_key() {
    let mut settings = EventSettings::default();
    settings.kinds.clear();
    settings.kinds.insert(
        EventKind::InstallAdded,
        KindSetting::new(false, Criticality::Alert),
    );

    assert_eq!(
        settings.effective(&EventKind::InstallAdded),
        KindSetting::new(false, Criticality::Alert)
    );
    assert_eq!(
        settings.effective(&EventKind::DeviceRemoved),
        KindSetting::new(true, Criticality::Log)
    );
    assert_eq!(
        settings.effective(&EventKind::Other("from_the_future".into())),
        KindSetting::new(true, Criticality::Notify)
    );
}

#[test]
fn settings_decode_missing_fields_as_defaults() {
    let settings: EventSettings = serde_json::from_str("{}").expect("empty object");
    assert_eq!(settings, EventSettings::default());
    let settings: EventSettings =
        serde_json::from_str(r#"{"kinds":{"device_added":{"enabled":false,"criticality":"Log"}}}"#)
            .expect("kinds only");
    assert_eq!(
        settings.effective(&EventKind::DeviceAdded),
        KindSetting::new(false, Criticality::Log)
    );
    assert_eq!(settings.system_files, SystemFileWatch::default());
}

/// The settings shape saved before `Notify` existed, encoded the way the
/// settings table holds it.
#[derive(Serialize)]
struct ThreeLevelSettings {
    kinds: BTreeMap<EventKind, KindSetting>,
    system_files: SystemFileWatch,
    network_throughput: LegacyThroughput,
}

#[derive(Serialize)]
struct LegacyThroughput {
    threshold_mbps: u32,
}

#[test]
fn three_level_settings_upgrade_to_the_current_scale() {
    let mut kinds = BTreeMap::new();
    let saved = [
        // Old default `Event` (which notified) takes the new default.
        (
            EventKind::InstallAdded,
            true,
            Criticality::Event,
            Criticality::Notify,
        ),
        // Old default `Log` takes the new default, whatever it is.
        (
            EventKind::DeviceRemoved,
            true,
            Criticality::Log,
            Criticality::Log,
        ),
        // Old default `Event` on a device kind takes the new default `Log`.
        (
            EventKind::DeviceAdded,
            true,
            Criticality::Event,
            Criticality::Log,
        ),
        (
            EventKind::ReachabilityIncident,
            true,
            Criticality::Log,
            Criticality::Notify,
        ),
        // A raised `Event` still notifies.
        (
            EventKind::ReachabilityIncident,
            true,
            Criticality::Event,
            Criticality::Notify,
        ),
        // `Log` below the old default and `Alert` keep their meaning.
        (
            EventKind::SystemFileChanged,
            true,
            Criticality::Log,
            Criticality::Log,
        ),
        (
            EventKind::DeviceAdded,
            true,
            Criticality::Alert,
            Criticality::Alert,
        ),
        (
            EventKind::Other("future".into()),
            false,
            Criticality::Event,
            Criticality::Notify,
        ),
    ];
    for (kind, enabled, old, new) in saved {
        kinds.insert(kind.clone(), KindSetting::new(enabled, old));
        let legacy = ThreeLevelSettings {
            kinds: kinds.clone(),
            system_files: SystemFileWatch {
                extra_paths: vec!["/etc/hosts".into()],
                ignore_paths: Vec::new(),
            },
            network_throughput: LegacyThroughput { threshold_mbps: 42 },
        };
        let bytes = rmp_serde::to_vec_named(&legacy).expect("encode");
        let upgraded: EventSettings = rmp_serde::from_slice(&bytes).expect("decode");
        assert_eq!(upgraded.schema_version, EVENT_SETTINGS_SCHEMA);
        assert_eq!(
            upgraded.kinds.get(&kind),
            Some(&KindSetting::new(enabled, new)),
            "{kind} saved as {old:?}"
        );
        assert_eq!(upgraded.kinds.len(), kinds.len(), "no entries are added");
        assert_eq!(upgraded.system_files, legacy.system_files);
        assert_eq!(upgraded.network_throughput.combined.threshold_mbps, 42);

        // Re-encoding writes the marker, so a second load is a no-op.
        let again: EventSettings =
            rmp_serde::from_slice(&rmp_serde::to_vec_named(&upgraded).expect("encode"))
                .expect("decode");
        assert_eq!(again, upgraded);
    }

    let json = r#"{"kinds":{"install_added":{"enabled":true,"criticality":"Event"}}}"#;
    let upgraded: EventSettings = serde_json::from_str(json).expect("json");
    assert_eq!(
        upgraded.effective(&EventKind::InstallAdded),
        KindSetting::new(true, Criticality::Notify)
    );
}

#[test]
fn current_schema_settings_decode_unchanged() {
    let mut settings = EventSettings::default();
    settings.kinds.insert(
        EventKind::InstallAdded,
        KindSetting::new(true, Criticality::Event),
    );
    settings.kinds.insert(
        EventKind::DeviceRemoved,
        KindSetting::new(true, Criticality::Log),
    );
    assert_round_trip(&settings);
    let json = serde_json::to_string(&settings).expect("json encode");
    assert!(json.contains("\"schema_version\":3"));
    let back: EventSettings = serde_json::from_str(&json).expect("json decode");
    assert_eq!(back, settings);
}

#[test]
fn settings_round_trip_through_messagepack_and_json() {
    let mut settings = EventSettings::default();
    settings.kinds.insert(
        EventKind::HardwareChanged(HardwareClass::Monitor),
        KindSetting::new(false, Criticality::Alert),
    );
    settings.kinds.insert(
        EventKind::Other("x".into()),
        KindSetting::new(true, Criticality::Log),
    );
    settings.system_files.extra_paths.push("/etc/hosts".into());
    settings.system_files.ignore_paths.push("/etc/*.bak".into());
    assert_round_trip(&settings);
    let json = serde_json::to_string(&settings).expect("json encode");
    assert!(json.contains("\"hardware_changed.monitor\":"));
    let back: EventSettings = serde_json::from_str(&json).expect("json decode");
    assert_eq!(back, settings);
}

#[test]
fn validate_accepts_absolute_paths_and_globs() {
    let mut settings = EventSettings::default();
    settings.system_files.extra_paths = vec![r"C:\Windows\System32\drivers\etc\hosts".into()];
    settings.system_files.ignore_paths = vec![
        r"D:\share\*.tmp".into(),
        "C:/Temp/?.log".into(),
        r"C:\Data\v1.2\...name".into(),
    ];
    assert_eq!(settings.validate_for(PathStyle::Windows), Ok(()));

    settings.system_files.extra_paths = vec!["/etc/hosts".into(), "/var/.cache".into()];
    settings.system_files.ignore_paths = vec![
        "/etc/*.bak".into(),
        "/var/cache".into(),
        "/home/u/...".into(),
        "/process".into(),
        "/srv/proc".into(),
    ];
    assert_eq!(settings.validate_for(PathStyle::Unix), Ok(()));
    assert_eq!(EventSettings::default().validate(), Ok(()));
}

#[test]
fn validate_rejects_each_path_rule() {
    let cases = [
        (PathStyle::Unix, String::new(), PathProblem::Empty),
        (
            PathStyle::Unix,
            format!("/{}", "a".repeat(MAX_WATCH_PATH_CHARS)),
            PathProblem::TooLong,
        ),
        (
            PathStyle::Unix,
            "/etc/\0hosts".into(),
            PathProblem::ContainsNul,
        ),
        (
            PathStyle::Unix,
            "etc/hosts".into(),
            PathProblem::NotAbsolute,
        ),
        (PathStyle::Unix, "*.bak".into(), PathProblem::NotAbsolute),
        (
            PathStyle::Unix,
            r"C:\Windows".into(),
            PathProblem::NotAbsolute,
        ),
        (
            PathStyle::Windows,
            "/etc/hosts".into(),
            PathProblem::NotAbsolute,
        ),
        (
            PathStyle::Windows,
            r"C:Windows".into(),
            PathProblem::NotAbsolute,
        ),
        (
            PathStyle::Windows,
            r"Windows\System32".into(),
            PathProblem::NotAbsolute,
        ),
        (
            PathStyle::Windows,
            r"\Windows".into(),
            PathProblem::NotAbsolute,
        ),
        (
            PathStyle::Windows,
            r"\\\share".into(),
            PathProblem::NotLocal,
        ),
        (
            PathStyle::Windows,
            r"\\server\share".into(),
            PathProblem::NotLocal,
        ),
        (
            PathStyle::Windows,
            r"\\server@80\x".into(),
            PathProblem::NotLocal,
        ),
        (
            PathStyle::Windows,
            r"\\server@SSL@443\DavWWWRoot\x".into(),
            PathProblem::NotLocal,
        ),
        (
            PathStyle::Windows,
            "//server/share".into(),
            PathProblem::NotLocal,
        ),
        (
            PathStyle::Windows,
            r"\/server\share".into(),
            PathProblem::NotLocal,
        ),
        (
            PathStyle::Windows,
            r"\\?\C:\Windows".into(),
            PathProblem::NotLocal,
        ),
        (
            PathStyle::Windows,
            r"\\?\UNC\server\share".into(),
            PathProblem::NotLocal,
        ),
        (
            PathStyle::Windows,
            r"\\.\PhysicalDrive0".into(),
            PathProblem::NotLocal,
        ),
        (
            PathStyle::Windows,
            "//./pipe/x".into(),
            PathProblem::NotLocal,
        ),
        (
            PathStyle::Windows,
            r"\??\C:\Windows".into(),
            PathProblem::NotLocal,
        ),
        (
            PathStyle::Windows,
            r"\??\UNC\server\share".into(),
            PathProblem::NotLocal,
        ),
        (
            PathStyle::Windows,
            r"Global\??\C:\x".into(),
            PathProblem::NotAbsolute,
        ),
        (
            PathStyle::Windows,
            r"1:\Windows".into(),
            PathProblem::NotAbsolute,
        ),
        (
            PathStyle::Windows,
            r"C:\Windows\..\Users".into(),
            PathProblem::DotComponent,
        ),
        (
            PathStyle::Windows,
            r"C:\Windows\.\System32".into(),
            PathProblem::DotComponent,
        ),
        (
            PathStyle::Windows,
            "C:/Windows/.. /Users".into(),
            PathProblem::DotComponent,
        ),
        (
            PathStyle::Windows,
            r"C:\Windows\...".into(),
            PathProblem::DotComponent,
        ),
        (
            PathStyle::Unix,
            "/proc".into(),
            PathProblem::PseudoFileSystem,
        ),
        (
            PathStyle::Unix,
            "/proc/1/environ".into(),
            PathProblem::PseudoFileSystem,
        ),
        (
            PathStyle::Unix,
            "//sys/kernel".into(),
            PathProblem::PseudoFileSystem,
        ),
        (
            PathStyle::Unix,
            "/dev/sda".into(),
            PathProblem::PseudoFileSystem,
        ),
        (
            PathStyle::Unix,
            "/etc/../proc/1".into(),
            PathProblem::DotComponent,
        ),
        (
            PathStyle::Unix,
            "/etc/./hosts".into(),
            PathProblem::DotComponent,
        ),
        (PathStyle::Unix, "/..".into(), PathProblem::DotComponent),
        (PathStyle::Unix, "./etc".into(), PathProblem::NotAbsolute),
    ];
    for (style, entry, problem) in cases {
        for list in [WatchList::ExtraPaths, WatchList::IgnorePaths] {
            let mut settings = EventSettings::default();
            let target = match list {
                WatchList::ExtraPaths => &mut settings.system_files.extra_paths,
                WatchList::IgnorePaths => &mut settings.system_files.ignore_paths,
            };
            *target = vec![if style == PathStyle::Unix {
                "/ok".into()
            } else {
                r"C:\ok".into()
            }];
            target.push(entry.clone());
            assert_eq!(
                settings.validate_for(style),
                Err(EventSettingsError::InvalidEntry {
                    list,
                    index: 1,
                    problem
                }),
                "{style:?} {entry:?}"
            );
        }
    }
    let exactly_max = format!("/{}", "a".repeat(MAX_WATCH_PATH_CHARS - 1));
    let mut settings = EventSettings::default();
    settings.system_files.extra_paths = vec![exactly_max];
    assert_eq!(settings.validate_for(PathStyle::Unix), Ok(()));
}

#[test]
fn validate_enforces_the_entry_count_limit() {
    let mut settings = EventSettings::default();
    settings.system_files.ignore_paths = vec!["/tmp".to_string(); MAX_WATCH_PATHS];
    assert_eq!(settings.validate_for(PathStyle::Unix), Ok(()));
    settings.system_files.ignore_paths.push("/tmp".into());
    assert_eq!(
        settings.validate_for(PathStyle::Unix),
        Err(EventSettingsError::TooManyEntries {
            list: WatchList::IgnorePaths,
            count: MAX_WATCH_PATHS + 1
        })
    );
    let mut settings = EventSettings::default();
    settings.system_files.extra_paths = vec!["/tmp".to_string(); MAX_WATCH_PATHS + 1];
    assert!(matches!(
        settings.validate_for(PathStyle::Unix),
        Err(EventSettingsError::TooManyEntries {
            list: WatchList::ExtraPaths,
            ..
        })
    ));
}

fn excluded(id: &str) -> EntityExclusion {
    EntityExclusion::new(id, format!("{id}.exe"), Some(format!(r"C:\Apps\{id}.exe")))
}

#[test]
fn an_exclusion_list_dedupes_by_app_and_removes_by_app() {
    let mut list = ExclusionList::default();
    assert!(list.add(excluded("app-1")));
    assert!(list.add(EntityExclusion::new("app-2", "Two", None)));
    assert!(!list.add(EntityExclusion::new("app-1", "Renamed", None)));
    assert_eq!(list.len(), 2);
    assert_eq!(list.get(0).map(|e| e.label.as_str()), Some("app-1.exe"));
    assert!(list.contains("app-2") && !list.contains("app-3"));
    assert!(list.remove("app-1"));
    assert!(!list.remove("app-1"));
    assert_eq!(
        list.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(),
        ["app-2"]
    );
}

#[test]
fn with_and_without_exclusion_are_idempotent_and_leave_no_empty_list() {
    let kind = EventKind::NetworkThroughput;
    let base = EventSettings::default();
    let once = base.with_exclusion(&kind, excluded("app-1"));
    assert_eq!(once.with_exclusion(&kind, excluded("app-1")), once);
    assert!(once.is_excluded(&kind, "app-1"));
    assert!(!once.is_excluded(&kind, "app-2"));
    assert!(!once.is_excluded(&EventKind::NetworkFirstSeen, "app-1"));
    assert_eq!(once.exclusions_for(&kind).len(), 1);

    let removed = once.without_exclusion(&kind, "app-1");
    assert_eq!(removed, base);
    assert!(removed.exclusions.is_empty());
    assert_eq!(removed.without_exclusion(&kind, "app-1"), base);
    assert!(removed.exclusions_for(&kind).is_empty());

    let system_files = base.with_exclusion(&EventKind::SystemFileChanged, excluded("file-1"));
    assert!(
        system_files.is_excluded(&EventKind::SystemFileChanged, "file-1"),
        "system files take exclusions like every other kind"
    );
}

#[test]
fn every_kind_maps_to_its_exclusion_subject() {
    use ExclusionSubject::*;
    for kind in every_kind() {
        let expected = match &kind {
            EventKind::NetworkFirstSeen | EventKind::NetworkThroughput => App,
            EventKind::NetworkServiceFirstSeen => Service,
            EventKind::InstallAdded
            | EventKind::InstallUpdated
            | EventKind::InstallRemoved
            | EventKind::InstallFailed => Package,
            EventKind::DeviceAdded | EventKind::DeviceRemoved | EventKind::HardwareChanged(_) => {
                Device
            }
            EventKind::ReachabilityIncident => Target,
            EventKind::AgentServiceChanged => Component,
            EventKind::SystemFileChanged => Path,
            EventKind::AgentUpdateAvailable | EventKind::AgentVersionChanged => Release,
            EventKind::EntityAction => Action,
            EventKind::Other(_) => Source,
        };
        assert_eq!(kind.exclusion_subject(), Some(expected), "{kind}");
        assert!(kind.supports_exclusions(), "{kind}");
    }
    for (subject, noun) in [
        (Package, "package"),
        (Path, "path"),
        (Release, "release"),
        (Action, "action"),
        (Source, "source"),
    ] {
        assert_eq!(subject.noun(), noun);
    }
}

/// A representative event of `kind` as the agent adapters build it.
fn sample_event(
    kind: &EventKind,
) -> (
    Option<SourceRef>,
    Vec<(&'static str, &'static str)>,
    Option<&'static str>,
) {
    let app = || {
        Some(SourceRef::NetworkApp {
            app_identity_id: "app-1".into(),
        })
    };
    match kind {
        EventKind::NetworkFirstSeen | EventKind::NetworkThroughput => (
            app(),
            vec![(field::EXE_PATH, "/usr/bin/curl")],
            Some("/usr/bin/curl"),
        ),
        EventKind::NetworkServiceFirstSeen => (
            app(),
            vec![(field::EXE_PATH, SVCHOST), (field::SERVICES, "Dnscache")],
            Some(SVCHOST),
        ),
        EventKind::InstallAdded
        | EventKind::InstallUpdated
        | EventKind::InstallRemoved
        | EventKind::InstallFailed => (
            Some(SourceRef::InstallPackage {
                key: "msi:contoso".into(),
            }),
            vec![(field::PACKAGE_NAME, "Contoso")],
            Some(r"C:\Program Files\Contoso"),
        ),
        EventKind::DeviceAdded | EventKind::DeviceRemoved | EventKind::HardwareChanged(_) => (
            Some(SourceRef::Device {
                device_id: r"USB\VID_046D&PID_C52B\5&1A2B".into(),
            }),
            vec![(field::DEVICE_NAME, "Receiver")],
            None,
        ),
        EventKind::ReachabilityIncident => (
            Some(SourceRef::ReachabilityTarget {
                target_id: "target-1".into(),
            }),
            vec![
                (field::TARGET, "target-1"),
                (field::REMOTE_HOST, "gateway.example"),
            ],
            None,
        ),
        EventKind::AgentServiceChanged => (
            None,
            vec![
                (field::SERVICE_STATUS, "degraded"),
                (field::COMPONENT, "store"),
            ],
            None,
        ),
        EventKind::SystemFileChanged => (
            None,
            vec![(field::FILE_PATH, "/etc/hosts"), (field::CHANGE, "created")],
            Some("/etc/hosts"),
        ),
        EventKind::AgentUpdateAvailable | EventKind::AgentVersionChanged => {
            (None, vec![(field::VERSION, "0.6.0")], None)
        }
        EventKind::EntityAction => (
            None,
            vec![
                (field::ACTION, "end_process"),
                (field::TARGET, "chrome.exe"),
            ],
            None,
        ),
        EventKind::Other(_) => (None, Vec::new(), None),
    }
}

#[test]
fn every_kind_yields_a_subject_and_a_default_pattern_that_matches_it() {
    for kind in every_kind() {
        let (source_ref, fields, path) = sample_event(&kind);
        let key = keyed_at(kind.clone(), source_ref, &fields, path)
            .unwrap_or_else(|| panic!("{kind} has no entity"));
        let subject = key.subject.clone().unwrap_or_default();
        assert!(!subject.is_empty(), "{kind}");
        assert!(!key.key.is_empty(), "{kind}");
        let pattern = key.pattern.clone().unwrap_or_default();
        let regex = ExclusionMatcher::compile_pattern(&pattern).expect("compiles");
        assert!(regex.is_match(&subject), "{kind}: {pattern} on {subject}");

        let entry = key.clone().into_pattern_exclusion();
        assert_eq!(entry.pattern.as_deref(), Some(pattern.as_str()), "{kind}");
        let settings = settings_with(&kind, vec![entry]);
        assert_eq!(settings.validate_for(PathStyle::Unix), Ok(()), "{kind}");
        let (matcher, skipped) = ExclusionMatcher::compile(&settings);
        assert!(skipped.is_empty(), "{kind}");
        assert!(matcher.excludes(&kind, &key), "{kind}");
    }
}

#[test]
fn each_kind_has_its_documented_subject() {
    let subject = |kind: EventKind| {
        let (source_ref, fields, path) = sample_event(&kind);
        keyed_at(kind, source_ref, &fields, path).unwrap()
    };
    let service = subject(EventKind::NetworkServiceFirstSeen);
    assert_eq!(service.subject, Some(format!("{SVCHOST}|Dnscache")));
    assert_eq!(
        service.pattern.as_deref(),
        Some(r"(?i)^C:\\Windows\\System32\\svchost\.exe\|Dnscache$")
    );
    let package = subject(EventKind::InstallAdded);
    assert_eq!(
        package.subject.as_deref(),
        Some(r"C:\Program Files\Contoso")
    );
    assert_eq!(package.key, "msi:contoso");
    let device = subject(EventKind::DeviceAdded);
    assert_eq!(
        device.subject.as_deref(),
        Some(r"USB\VID_046D&PID_C52B\5&1A2B")
    );
    assert_eq!(
        device.pattern.as_deref(),
        Some(r"^USB\\VID_046D\&PID_C52B\\5\&1A2B$")
    );
    let target = subject(EventKind::ReachabilityIncident);
    assert_eq!(target.subject.as_deref(), Some("gateway.example"));
    assert_eq!(target.key, "target-1");
    assert_eq!(
        subject(EventKind::AgentServiceChanged).subject.as_deref(),
        Some("store")
    );

    let file = subject(EventKind::SystemFileChanged);
    assert_eq!(file.subject.as_deref(), Some("/etc/hosts"));
    assert_eq!(file.pattern.as_deref(), Some("^/etc/hosts$"));
    assert_eq!(file.label, "hosts");
    assert_eq!(file.detail.as_deref(), Some("/etc/hosts"));
    assert_eq!(file.key, ExclusionList::pattern_key("^/etc/hosts$"));
    let from_field = keyed_at(
        EventKind::SystemFileChanged,
        None,
        &[(field::FILE_PATH, r"\\server\share\hosts")],
        None,
    )
    .unwrap();
    assert_eq!(
        from_field.subject.as_deref(),
        Some(r"\\server\share\hosts"),
        "the file_path field stands in for a path the event could not carry"
    );

    let release = subject(EventKind::AgentUpdateAvailable);
    assert_eq!(release.subject.as_deref(), Some("arcane-uplink/0.6.0"));
    assert_eq!(
        release.pattern.as_deref(),
        Some(r"^arcane\-uplink/0\.6\.0$")
    );
    let unversioned = keyed(EventKind::AgentVersionChanged, None, &[]).unwrap();
    assert_eq!(unversioned.subject.as_deref(), Some(AGENT_SOURCE));
    assert_ne!(unversioned.key, release.key);

    assert_eq!(
        subject(EventKind::EntityAction).subject.as_deref(),
        Some("end_process/chrome.exe")
    );
    let untargeted = keyed(
        EventKind::EntityAction,
        None,
        &[(field::ACTION, "deleted_open_files"), (field::TARGET, "")],
    )
    .unwrap();
    assert_eq!(untargeted.subject.as_deref(), Some("deleted_open_files"));

    let other = EventKind::Other("usb_storage_mounted".into());
    assert_eq!(
        keyed(other.clone(), None, &[]).unwrap().subject.as_deref(),
        Some("usb_storage_mounted")
    );
    assert_eq!(
        keyed_at(other, None, &[], Some("/media/usb"))
            .unwrap()
            .subject
            .as_deref(),
        Some("/media/usb")
    );
}

#[test]
fn a_service_pattern_excludes_only_the_service_it_was_made_for() {
    let kind = EventKind::NetworkServiceFirstSeen;
    let hosting = |service: &str| {
        keyed_at(
            kind.clone(),
            Some(SourceRef::NetworkApp {
                app_identity_id: format!("svc-{service}"),
            }),
            &[(field::EXE_PATH, SVCHOST), (field::SERVICES, service)],
            Some(SVCHOST),
        )
        .unwrap()
    };
    let dnscache = hosting("Dnscache");
    assert_eq!(dnscache.subject, Some(format!("{SVCHOST}|Dnscache")));
    let settings = settings_with(&kind, vec![dnscache.clone().into_pattern_exclusion()]);
    let (matcher, _) = ExclusionMatcher::compile(&settings);
    assert!(matcher.excludes(&kind, &dnscache));
    assert!(!matcher.excludes(&kind, &hosting("Wcmsvc")));
}

#[test]
fn a_system_file_pattern_survives_an_edit_and_keeps_its_key() {
    let kind = EventKind::SystemFileChanged;
    let at = |path: &str| {
        keyed_at(
            kind.clone(),
            None,
            &[(field::FILE_PATH, path), (field::CHANGE, "created")],
            Some(path),
        )
        .unwrap()
    };
    let hosts = at("/etc/hosts");
    assert_eq!(hosts.key, at("/etc/hosts").key, "the key is stable");
    assert_ne!(hosts.key, at("/etc/passwd").key);

    let mut list: ExclusionList = [hosts.clone().into_pattern_exclusion()]
        .into_iter()
        .collect();
    assert!(list.set_pattern(&hosts.key, Some("^/etc/(hosts|passwd)$".into())));
    let mut settings = EventSettings::default();
    settings.exclusions.insert(kind.clone(), list);
    let (matcher, _) = ExclusionMatcher::compile(&settings);
    assert!(matcher.excludes(&kind, &at("/etc/passwd")));
    assert!(!matcher.excludes(&kind, &at("/etc/shadow")));
    assert!(
        settings.exclusions_for(&kind).contains(&hosts.key),
        "editing the pattern keeps the entry's identity"
    );
}

fn keyed(
    kind: EventKind,
    source_ref: Option<SourceRef>,
    fields: &[(&str, &str)],
) -> Option<ExclusionKey> {
    keyed_at(kind, source_ref, fields, None)
}

fn keyed_at(
    kind: EventKind,
    source_ref: Option<SourceRef>,
    fields: &[(&str, &str)],
    path: Option<&str>,
) -> Option<ExclusionKey> {
    let fields: Vec<_> = fields
        .iter()
        .map(|(k, v)| EventField::new(*k, *v))
        .collect();
    let from_draft = ExclusionKey::of(&kind, source_ref.as_ref(), &fields, path);
    let mut stored = record(1, kind);
    stored.source_ref = source_ref;
    stored.fields = fields;
    stored.path = path.map(str::to_owned);
    assert_eq!(
        ExclusionKey::of(
            &stored.kind,
            stored.source_ref.as_ref(),
            &stored.fields,
            stored.path.as_deref()
        ),
        from_draft
    );
    from_draft
}

#[test]
fn exclusion_keys_come_from_each_kinds_entity() {
    let app = SourceRef::NetworkApp {
        app_identity_id: "app-1".into(),
    };
    let key = keyed(
        EventKind::NetworkThroughput,
        Some(app.clone()),
        &[(field::EXE_PATH, "/usr/bin/curl")],
    )
    .unwrap();
    assert_eq!(
        (key.key.as_str(), key.label.as_str(), key.detail.as_deref()),
        ("app-1", "curl", Some("/usr/bin/curl"))
    );
    let key = keyed(
        EventKind::NetworkFirstSeen,
        Some(app.clone()),
        &[(field::APP_NAME, "Curl")],
    )
    .unwrap();
    assert_eq!((key.key.as_str(), key.label.as_str()), ("app-1", "Curl"));
    assert!(keyed(EventKind::NetworkServiceFirstSeen, Some(app), &[]).is_some());

    let package = SourceRef::InstallPackage { key: "pkg".into() };
    let key = keyed(
        EventKind::InstallAdded,
        Some(package),
        &[(field::PACKAGE_NAME, "Pkg")],
    )
    .unwrap();
    assert_eq!((key.key.as_str(), key.label.as_str()), ("pkg", "Pkg"));

    let device = SourceRef::Device {
        device_id: "dev".into(),
    };
    let key = keyed(
        EventKind::HardwareChanged(HardwareClass::Gpu),
        Some(device),
        &[(field::DEVICE_NAME, "Card")],
    )
    .unwrap();
    assert_eq!((key.key.as_str(), key.label.as_str()), ("dev", "Card"));

    let target = SourceRef::ReachabilityTarget {
        target_id: "t1".into(),
    };
    let key = keyed(
        EventKind::ReachabilityIncident,
        Some(target),
        &[(field::TARGET, "example.com")],
    )
    .unwrap();
    assert_eq!(
        (key.key.as_str(), key.label.as_str()),
        ("t1", "example.com")
    );
}

#[test]
fn service_changes_key_only_on_health_events_with_a_component() {
    let health = [
        (field::SERVICE_STATUS, "degraded"),
        (field::COMPONENT, "queue"),
    ];
    let key = keyed(EventKind::AgentServiceChanged, None, &health).unwrap();
    assert_eq!(key.key, "queue");
    let recovered = [
        (field::SERVICE_STATUS, "recovered"),
        (field::COMPONENT, "queue"),
    ];
    assert!(keyed(EventKind::AgentServiceChanged, None, &recovered).is_some());
    let lifecycle = [(field::SERVICE_STATUS, "started")];
    assert_eq!(
        keyed(EventKind::AgentServiceChanged, None, &lifecycle),
        None
    );
    let wrong = [
        (field::SERVICE_STATUS, "started"),
        (field::COMPONENT, "queue"),
    ];
    assert_eq!(keyed(EventKind::AgentServiceChanged, None, &wrong), None);
}

#[test]
fn events_missing_their_entity_have_no_key() {
    let app = SourceRef::NetworkApp {
        app_identity_id: "app-1".into(),
    };
    assert_eq!(
        keyed(EventKind::SystemFileChanged, Some(app.clone()), &[]),
        None,
        "a system file event without a path"
    );
    assert_eq!(
        keyed(EventKind::EntityAction, Some(app), &[(field::TARGET, "x")]),
        None,
        "an entity action without its action"
    );
    assert_eq!(keyed(EventKind::NetworkThroughput, None, &[]), None);

    let recorded_before_addresses = keyed(
        EventKind::ReachabilityIncident,
        Some(SourceRef::ReachabilityTarget {
            target_id: "target-1".into(),
        }),
        &[(field::TARGET, "target-1")],
    )
    .unwrap();
    assert_eq!(recorded_before_addresses.key, "target-1");
    assert_eq!(recorded_before_addresses.subject, None);
    assert_eq!(recorded_before_addresses.pattern, None);
    assert_eq!(
        recorded_before_addresses.into_pattern_exclusion().pattern,
        None,
        "without a subject the entry matches by key"
    );
}

#[test]
fn old_exclusion_json_decodes_and_round_trips_with_the_same_names() {
    let old = r#"{"app_identity_id":"x","label":"y","exe_path":"p"}"#;
    let entry: EntityExclusion = serde_json::from_str(old).unwrap();
    assert_eq!(entry, EntityExclusion::new("x", "y", Some("p".into())));
    assert_eq!(serde_json::to_string(&entry).unwrap(), old);
}

#[test]
fn long_package_keys_validate_and_control_characters_do_not() {
    let kind = EventKind::InstallAdded;
    let with = |key: String| {
        let mut settings = EventSettings::default();
        settings.exclusions.insert(
            kind.clone(),
            [EntityExclusion::new(key, "p", None)].into_iter().collect(),
        );
        settings.validate_for(PathStyle::Unix)
    };
    assert_eq!(with("k".repeat(300)), Ok(()));
    assert!(with("k\u{7}".into()).is_err());
}

#[test]
fn exclusions_round_trip_and_older_settings_decode_without_any() {
    let settings = EventSettings::default()
        .with_exclusion(&EventKind::NetworkThroughput, excluded("app-1"))
        .with_exclusion(
            &EventKind::NetworkThroughput,
            EntityExclusion::new("app-2", "Two", None),
        );
    assert_round_trip(&settings);
    let json = serde_json::to_string(&settings).expect("json encode");
    assert!(json.contains(r#""exclusions":{"network_throughput":[{"app_identity_id":"app-1""#));
    let back: EventSettings = serde_json::from_str(&json).expect("json decode");
    assert_eq!(back, settings);

    let default_json = serde_json::to_string(&EventSettings::default()).expect("encode");
    assert!(
        !default_json.contains("exclusions"),
        "no exclusions are not written"
    );

    for old in [
        r#"{"kinds":{"install_added":{"enabled":true,"criticality":"Event"}}}"#,
        r#"{"schema_version":2,"kinds":{}}"#,
        r#"{"schema_version":3,"kinds":{},"system_files":{},"network_throughput":{}}"#,
    ] {
        let decoded: EventSettings = serde_json::from_str(old).expect("decode");
        assert!(decoded.exclusions.is_empty(), "{old}");
        assert_eq!(decoded.schema_version, 3);
    }
    let emptied: EventSettings =
        serde_json::from_str(r#"{"exclusions":{"network_throughput":[]}}"#).expect("decode");
    assert!(emptied.exclusions.is_empty(), "empty lists are dropped");
}

#[test]
fn validate_refuses_bad_exclusions() {
    let kind = EventKind::NetworkThroughput;
    let with = |kind: EventKind, entries: Vec<EntityExclusion>| {
        let mut settings = EventSettings::default();
        settings
            .exclusions
            .insert(kind, entries.into_iter().collect());
        settings.validate()
    };
    assert_eq!(with(kind.clone(), vec![excluded("app-1")]), Ok(()));
    assert_eq!(with(EventKind::SystemFileChanged, Vec::new()), Ok(()));

    // Kinds once refused with `ExclusionsNotSupported` now take exclusions.
    for formerly_unsupported in [
        EventKind::SystemFileChanged,
        EventKind::AgentVersionChanged,
        EventKind::AgentUpdateAvailable,
        EventKind::EntityAction,
        EventKind::Other("future".into()),
    ] {
        assert_eq!(
            with(formerly_unsupported.clone(), vec![excluded("app-1")]),
            Ok(()),
            "{formerly_unsupported}"
        );
    }

    let many: Vec<_> = (0..=MAX_EXCLUSIONS)
        .map(|i| excluded(&format!("app-{i}")))
        .collect();
    assert_eq!(with(kind.clone(), many[..MAX_EXCLUSIONS].to_vec()), Ok(()));
    assert_eq!(
        with(kind.clone(), many),
        Err(EventSettingsError::TooManyExclusions {
            kind: kind.clone(),
            count: MAX_EXCLUSIONS + 1
        })
    );

    let cases = [
        (
            EntityExclusion::new("", "x", None),
            ExclusionProblem::EmptyId,
        ),
        (
            EntityExclusion::new("a".repeat(MAX_EXCLUSION_ID_BYTES + 1), "x", None),
            ExclusionProblem::IdTooLong,
        ),
        (
            EntityExclusion::new("app-\n1", "x", None),
            ExclusionProblem::IdContainsControl,
        ),
        (
            EntityExclusion::new(uplink_core::identity::UNKNOWN_PROCESS_ID, "Unknown", None),
            ExclusionProblem::UnknownProcess,
        ),
        (
            EntityExclusion::new("app-9", "n".repeat(MAX_EXCLUSION_LABEL_BYTES + 1), None),
            ExclusionProblem::LabelTooLong,
        ),
        (
            EntityExclusion::new("app-9", "x", Some("p".repeat(limits::MAX_PATH_BYTES + 1))),
            ExclusionProblem::PathTooLong,
        ),
        (excluded("app-0"), ExclusionProblem::Duplicate),
    ];
    for (entry, problem) in cases {
        assert_eq!(
            with(kind.clone(), vec![excluded("app-0"), entry.clone()]),
            Err(EventSettingsError::InvalidExclusion {
                kind: kind.clone(),
                index: 1,
                problem
            }),
            "{entry:?}"
        );
    }
    let at_limits = EntityExclusion::new(
        "a".repeat(MAX_EXCLUSION_ID_BYTES),
        "n".repeat(MAX_EXCLUSION_LABEL_BYTES),
        Some("p".repeat(limits::MAX_PATH_BYTES)),
    );
    assert_eq!(with(kind, vec![at_limits]), Ok(()));
}

const SVCHOST: &str = r"C:\Windows\System32\svchost.exe";

fn app_entity(key: &str, subject: Option<&str>) -> ExclusionKey {
    ExclusionKey {
        key: key.into(),
        label: key.into(),
        detail: None,
        subject: subject.map(str::to_owned),
        pattern: None,
    }
}

fn settings_with(kind: &EventKind, entries: Vec<EntityExclusion>) -> EventSettings {
    let mut settings = EventSettings::default();
    settings
        .exclusions
        .insert(kind.clone(), entries.into_iter().collect());
    settings
}

fn one_per_unknown_kind(count: usize, pattern: impl Fn(usize) -> String) -> EventSettings {
    let mut settings = EventSettings::default();
    for index in 0..count {
        let entry = EntityExclusion::new("entry", "Entry", None).with_pattern(pattern(index));
        settings = settings.with_exclusion(&EventKind::Other(format!("kind-{index:05}")), entry);
    }
    settings
}

#[test]
fn many_unknown_kinds_are_refused_by_the_total_count() {
    // Exact keys only, so the compiled budget plays no part.
    let mut settings = EventSettings::default();
    for index in 0..=MAX_TOTAL_EXCLUSIONS {
        let entry = EntityExclusion::new("entry", "Entry", None);
        settings = settings.with_exclusion(&EventKind::Other(format!("kind-{index:05}")), entry);
    }
    let refused = settings.validate().expect_err("too many in total");
    assert_eq!(
        refused,
        EventSettingsError::TooManyTotalExclusions {
            count: MAX_TOTAL_EXCLUSIONS + 1
        }
    );
    assert!(refused.to_string().contains("1024"), "{refused}");

    let (_, skipped) = ExclusionMatcher::compile(&settings);
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].problem, ExclusionProblem::OverBudget);
}

#[test]
fn patterns_past_the_compiled_budget_are_refused_and_skipped() {
    let settings = one_per_unknown_kind(600, |index| format!("^{index}a{{3000}}$"));
    let refused = settings.validate().expect_err("too large");
    assert_eq!(refused, EventSettingsError::ExclusionsTooLarge);
    assert!(refused.to_string().contains("64 MiB"), "{refused}");

    let (matcher, skipped) = ExclusionMatcher::compile(&settings);
    assert!(!matcher.is_empty());
    assert!(skipped
        .iter()
        .all(|skip| skip.problem == ExclusionProblem::OverBudget));
    let kept = 600 - skipped.len();
    assert_eq!(
        skipped[0].kind,
        EventKind::Other(format!("kind-{kept:05}")),
        "everything from the first pattern over the budget on"
    );
}

#[test]
fn a_full_set_of_generated_path_patterns_is_within_the_limits() {
    let mut settings = EventSettings::default();
    for index in 0..512 {
        let path = format!(r"C:\Program Files\Vendor\App{index}\1.2.3\app.exe");
        let entry = EntityExclusion::new(format!("app-{index}"), "App", None)
            .with_pattern(ExclusionPattern::for_path(&path));
        let kind = if index < 256 {
            EventKind::NetworkFirstSeen
        } else {
            EventKind::NetworkThroughput
        };
        settings = settings.with_exclusion(&kind, entry);
    }
    assert_eq!(settings.validate(), Ok(()));
    assert!(ExclusionMatcher::compile(&settings).1.is_empty());
}

#[test]
fn stored_unknown_kind_exclusions_round_trip_and_only_new_ones_are_refused() {
    let stored = one_per_unknown_kind(2, |_| "x".into());
    let json = serde_json::to_string(&stored).expect("encode");
    let decoded: EventSettings = serde_json::from_str(&json).expect("decode");
    assert_eq!(decoded, stored);
    assert_eq!(decoded.validate(), Ok(()));
    assert_eq!(decoded.check_added_exclusions(&stored), Ok(()));
    assert_eq!(
        stored.check_added_exclusions(&EventSettings::default()),
        Err(EventSettingsError::UnknownKindExclusion)
    );
    let removed = stored.without_exclusion(&EventKind::Other("kind-00000".into()), "entry");
    assert_eq!(removed.check_added_exclusions(&stored), Ok(()));
}

#[test]
fn app_subjects_are_the_program_path_and_the_service_it_runs() {
    let app = || {
        Some(SourceRef::NetworkApp {
            app_identity_id: "app-1".into(),
        })
    };
    let subject = |kind: EventKind, fields: &[(&str, &str)], path: Option<&str>| {
        keyed_at(kind, app(), fields, path).and_then(|key| key.subject)
    };
    let kind = EventKind::NetworkThroughput;
    assert_eq!(
        subject(
            kind.clone(),
            &[(field::EXE_PATH, "/usr/bin/curl")],
            Some("/usr/bin/curl")
        )
        .as_deref(),
        Some("/usr/bin/curl")
    );
    assert_eq!(
        subject(kind.clone(), &[(field::EXE_PATH, "/usr/bin/curl")], None).as_deref(),
        Some("/usr/bin/curl"),
        "the exe_path field stands in for a missing path"
    );
    assert_eq!(subject(kind, &[], None), None);

    let service = EventKind::NetworkServiceFirstSeen;
    assert_eq!(
        subject(
            service.clone(),
            &[(field::SERVICES, "Dnscache, Wcmsvc")],
            Some(SVCHOST)
        ),
        Some(format!("{SVCHOST}|Dnscache, Wcmsvc"))
    );
    assert_eq!(
        subject(
            service,
            &[
                (field::SERVICES, "ignored"),
                (field::SYSTEMD_UNIT, "backup.service")
            ],
            Some("/usr/bin/python3")
        )
        .as_deref(),
        Some("/usr/bin/python3|backup.service")
    );

    let package = keyed_at(
        EventKind::InstallAdded,
        Some(SourceRef::InstallPackage { key: "pkg".into() }),
        &[],
        Some("/opt/pkg"),
    )
    .unwrap();
    assert_eq!(package.subject.as_deref(), Some("/opt/pkg"));
}

#[test]
fn a_legacy_entry_matches_its_own_key_and_not_another_service_on_the_program() {
    let kind = EventKind::NetworkServiceFirstSeen;
    let settings = settings_with(
        &kind,
        vec![EntityExclusion::new(
            "svc-dnscache",
            "Dnscache",
            Some(SVCHOST.into()),
        )],
    );
    let (matcher, skipped) = ExclusionMatcher::compile(&settings);
    assert!(skipped.is_empty());
    let dnscache = format!("{SVCHOST}|Dnscache");
    let wcmsvc = format!("{SVCHOST}|Wcmsvc");
    assert!(matcher.excludes(&kind, &app_entity("svc-dnscache", Some(&dnscache))));
    assert!(matcher.excludes(&kind, &app_entity("svc-dnscache", None)));
    assert!(!matcher.excludes(&kind, &app_entity("svc-wcmsvc", Some(&wcmsvc))));
    assert!(
        !matcher.excludes(&kind, &app_entity("svc-wcmsvc", Some(SVCHOST))),
        "a legacy entry never matches by path"
    );
    assert!(!matcher.excludes(
        &EventKind::NetworkFirstSeen,
        &app_entity("svc-dnscache", None)
    ));
}

#[test]
fn a_pattern_entry_matches_its_subject_instead_of_its_key() {
    let kind = EventKind::NetworkThroughput;
    let discord = r"C:\Users\x\AppData\Local\Discord\app-1.0.9\Discord.exe";
    let settings = settings_with(
        &kind,
        vec![EntityExclusion::new("app-1", "Discord", None)
            .with_pattern(ExclusionPattern::for_path(discord))],
    );
    let (matcher, _) = ExclusionMatcher::compile(&settings);
    let updated = r"C:\Users\x\AppData\Local\Discord\app-1.0.10\Discord.exe";
    assert!(matcher.excludes(&kind, &app_entity("app-1", Some(discord))));
    assert!(matcher.excludes(&kind, &app_entity("app-2", Some(updated))));
    assert!(!matcher.excludes(&kind, &app_entity("app-1", Some(r"C:\Tools\curl.exe"))));
    assert!(!matcher.excludes(&kind, &app_entity("app-1", None)));
    assert!(!matcher.excludes(
        &EventKind::NetworkFirstSeen,
        &app_entity("app-1", Some(discord))
    ));

    let service = EventKind::NetworkServiceFirstSeen;
    let settings = settings_with(
        &service,
        vec![EntityExclusion::new("svc", "Dnscache", None)
            .with_pattern(ExclusionPattern::for_service(SVCHOST, "Dnscache"))],
    );
    let (matcher, _) = ExclusionMatcher::compile(&settings);
    let on = |services: &str| app_entity("other", Some(&format!("{SVCHOST}|{services}")));
    assert!(matcher.excludes(&service, &on("Dnscache")));
    assert!(!matcher.excludes(&service, &on("Wcmsvc")));
}

#[test]
fn validate_refuses_bad_patterns() {
    let kind = EventKind::NetworkThroughput;
    let with = |pattern: &str| {
        settings_with(
            &kind,
            vec![
                excluded("app-0").with_pattern("^a$"),
                EntityExclusion::new("app-1", "x", None).with_pattern(pattern),
            ],
        )
        .validate_for(PathStyle::Unix)
    };
    let refused = |problem| {
        Err(EventSettingsError::InvalidExclusion {
            kind: kind.clone(),
            index: 1,
            problem,
        })
    };
    assert_eq!(with("^b$"), Ok(()));
    assert_eq!(with(&"a".repeat(MAX_EXCLUSION_PATTERN_BYTES)), Ok(()));
    assert_eq!(with(""), refused(ExclusionProblem::PatternEmpty));
    assert_eq!(
        with(&"a".repeat(MAX_EXCLUSION_PATTERN_BYTES + 1)),
        refused(ExclusionProblem::PatternTooLong)
    );
    assert_eq!(with("(unclosed"), refused(ExclusionProblem::PatternInvalid));
    assert_eq!(
        with(r"(?:\w{100}){100}"),
        refused(ExclusionProblem::PatternTooComplex)
    );
    assert_eq!(with("^a$"), refused(ExclusionProblem::DuplicatePattern));

    let legacy_twins = settings_with(
        &kind,
        vec![
            EntityExclusion::new("app-0", "x", None),
            EntityExclusion::new("app-1", "x", None),
        ],
    );
    assert_eq!(
        legacy_twins.validate_for(PathStyle::Unix),
        Ok(()),
        "entries without a pattern are not duplicates of each other"
    );
}

#[test]
fn unusable_patterns_are_skipped_at_load_and_the_others_still_match() {
    let kind = EventKind::NetworkThroughput;
    let settings = settings_with(
        &kind,
        vec![
            EntityExclusion::new("app-0", "x", None).with_pattern("^/opt/good$"),
            EntityExclusion::new("app-1", "x", None).with_pattern("(unclosed"),
            EntityExclusion::new("legacy", "x", None),
            EntityExclusion::new("app-3", "x", None)
                .with_pattern("a".repeat(MAX_EXCLUSION_PATTERN_BYTES + 1)),
        ],
    );
    assert!(settings.validate_for(PathStyle::Unix).is_err());
    let (matcher, skipped) = ExclusionMatcher::compile(&settings);
    assert_eq!(
        skipped,
        [
            SkippedExclusion {
                kind: kind.clone(),
                index: 1,
                problem: ExclusionProblem::PatternInvalid,
            },
            SkippedExclusion {
                kind: kind.clone(),
                index: 3,
                problem: ExclusionProblem::PatternTooLong,
            },
        ]
    );
    assert!(matcher.excludes(&kind, &app_entity("app-9", Some("/opt/good"))));
    assert!(matcher.excludes(&kind, &app_entity("legacy", None)));
    assert!(!matcher.excludes(&kind, &app_entity("app-1", Some("(unclosed"))));
}

#[test]
fn settings_without_patterns_decode_to_none_and_patterns_round_trip() {
    let json = r#"{"exclusions":{"network_throughput":[{"app_identity_id":"x","label":"y"}]}}"#;
    let decoded: EventSettings = serde_json::from_str(json).expect("decode");
    let entry = decoded
        .exclusions_for(&EventKind::NetworkThroughput)
        .get(0)
        .expect("entry");
    assert_eq!(entry.pattern, None);

    let with_pattern = EventSettings::default().with_exclusion(
        &EventKind::NetworkThroughput,
        excluded("app-1").with_pattern(r"(?i)^C:\\Apps\\app\-1\.exe$"),
    );
    assert_round_trip(&with_pattern);
    let json = serde_json::to_string(&with_pattern).expect("encode");
    assert!(json.contains(r#""pattern":"#), "{json}");
    let back: EventSettings = serde_json::from_str(&json).expect("decode");
    assert_eq!(back, with_pattern);
}

#[test]
fn fresh_pattern_keys_are_stable_and_suffixed_on_collision() {
    let mut list = ExclusionList::default();
    // FNV-1a 64 of "a", the published test vector.
    assert_eq!(list.fresh_pattern_key("a"), "pattern:af63dc4c8601ec8c");
    assert_eq!(list.fresh_pattern_key("a"), list.fresh_pattern_key("a"));
    assert_ne!(list.fresh_pattern_key("a"), list.fresh_pattern_key("b"));
    let key = list.fresh_pattern_key("^a$");
    assert!(list.add(EntityExclusion::new(key.clone(), "a", None).with_pattern("^a$")));
    let second = list.fresh_pattern_key("^a$");
    assert_eq!(second, format!("{key}-2"));
    assert!(list.add(EntityExclusion::new(second, "a", None)));
    assert_eq!(list.fresh_pattern_key("^a$"), format!("{key}-3"));
}

#[test]
fn editing_a_pattern_keeps_the_entry_identity() {
    let mut list: ExclusionList = [excluded("app-1")].into_iter().collect();
    assert!(!list.contains_pattern("^x$"));
    assert!(list.set_pattern("app-1", Some("^x$".into())));
    assert!(!list.set_pattern("app-1", Some("^x$".into())));
    assert!(!list.set_pattern("missing", Some("^y$".into())));
    assert!(list.contains_pattern("^x$"));
    let entry = list.find("app-1").expect("entry");
    assert_eq!(entry.pattern.as_deref(), Some("^x$"));
    assert_eq!(entry.label, "app-1.exe");
    assert_eq!(list.len(), 1);
}

#[test]
fn generated_path_patterns_fit_the_size_limit() {
    let long = format!(
        r"C:\Users\someone\AppData\Local\{}\app-12.3.4\Program With A Long Name.exe",
        "Vendor Name With Many Words\\Product".repeat(4)
    );
    assert!(ExclusionMatcher::compile_pattern(&ExclusionPattern::for_path(&long)).is_ok());
    assert!(
        ExclusionMatcher::compile_pattern(&ExclusionPattern::for_service(
            SVCHOST,
            "Dnscache, Wcmsvc, LanmanWorkstation"
        ))
        .is_ok()
    );
}

/// The UI sends the newest id it has shown; an event appended after the
/// click has a larger id and so stays unread.
#[test]
fn mark_all_read_covers_only_ids_up_to_the_clicked_watermark() {
    let click = ConfigureCommand::MarkAllRead { up_to_id: 10 };
    assert!(click.marks_read(&record(9, EventKind::InstallAdded)));
    assert!(click.marks_read(&record(10, EventKind::InstallAdded)));
    assert!(!click.marks_read(&record(11, EventKind::InstallAdded)));

    let single = ConfigureCommand::MarkRead { ids: vec![3, 7] };
    assert!(single.marks_read(&record(7, EventKind::DeviceAdded)));
    assert!(!single.marks_read(&record(8, EventKind::DeviceAdded)));
    assert!(!ConfigureCommand::SetSettings(EventSettings::default())
        .marks_read(&record(1, EventKind::DeviceAdded)));
    assert!(!ConfigureCommand::SetWatchPaths(WatchGuard::default())
        .marks_read(&record(1, EventKind::DeviceAdded)));
    assert!(!ConfigureCommand::MarkUnread { ids: vec![7] }
        .marks_read(&record(7, EventKind::DeviceAdded)));
}

fn full_guard() -> WatchGuard {
    WatchGuard {
        system_files: Some(SystemFileWatch {
            extra_paths: vec!["/etc/hosts".into()],
            ignore_paths: vec!["/etc/*.bak".into()],
        }),
        system_file_changed: Some(KindSetting::new(false, Criticality::Log)),
        excluded_mode: Some(ExcludedMode::Ignore),
        system_file_exclusions: Some(
            [EntityExclusion::new("file-1", "hosts", None).with_pattern("^/etc/hosts$")]
                .into_iter()
                .collect(),
        ),
    }
}

#[test]
fn set_watch_paths_round_trips_and_absent_fields_decode_as_none() {
    for guard in [WatchGuard::default(), full_guard()] {
        assert_round_trip(&Command::Configure(ConfigureCommand::SetWatchPaths(guard)));
    }
    let guard: WatchGuard = serde_json::from_str("{}").expect("empty object");
    assert_eq!(guard, WatchGuard::default());
    let guard: WatchGuard =
        serde_json::from_str(r#"{"system_file_changed":{"enabled":true,"criticality":"Alert"}}"#)
            .expect("kind only");
    assert_eq!(guard.system_files, None);
    assert_eq!(
        guard.system_file_changed,
        Some(KindSetting::new(true, Criticality::Alert))
    );
    assert_eq!(guard.excluded_mode, None);
    let guard: WatchGuard =
        serde_json::from_str(r#"{"excluded_mode":"Ignore"}"#).expect("mode only");
    assert_eq!(guard.excluded_mode, Some(ExcludedMode::Ignore));
    assert_eq!(guard.system_files, None);
    assert_eq!(guard.system_file_exclusions, None);
    let json = serde_json::to_string(&guard).expect("encode");
    assert!(
        !json.contains("system_file_exclusions"),
        "an absent list is not written, so older agents see the same payload: {json}"
    );
    let guard: WatchGuard =
        serde_json::from_str(r#"{"system_file_exclusions":[]}"#).expect("an empty list");
    assert_eq!(guard.system_file_exclusions, Some(ExclusionList::default()));
}

#[test]
fn a_watch_guard_replaces_only_its_own_fields() {
    let mut current = EventSettings::default();
    current.system_files.extra_paths.push("/srv".into());
    current.kinds.insert(
        EventKind::InstallAdded,
        KindSetting::new(false, Criticality::Log),
    );
    current.network_throughput.combined.threshold_mbps = 42;
    assert_eq!(WatchGuard::default().applied_to(&current), current);

    let applied = full_guard().applied_to(&current);
    assert_eq!(applied.system_files, full_guard().system_files.unwrap());
    assert_eq!(
        applied.effective(&EventKind::SystemFileChanged),
        KindSetting::new(false, Criticality::Log)
    );
    assert_eq!(
        applied.effective(&EventKind::InstallAdded),
        KindSetting::new(false, Criticality::Log)
    );
    assert_eq!(applied.network_throughput, current.network_throughput);
    assert_eq!(applied.excluded_mode, ExcludedMode::Ignore);
    assert_eq!(
        applied.exclusions_for(&EventKind::SystemFileChanged),
        &full_guard().system_file_exclusions.unwrap()
    );

    let other_kind = current.with_exclusion(
        &EventKind::InstallAdded,
        EntityExclusion::new("pkg", "Pkg", None),
    );
    let cleared = WatchGuard {
        system_file_exclusions: Some(ExclusionList::default()),
        ..WatchGuard::default()
    }
    .applied_to(&full_guard().applied_to(&other_kind));
    assert!(
        !cleared
            .exclusions
            .contains_key(&EventKind::SystemFileChanged),
        "an empty list removes the entry"
    );
    assert!(cleared.is_excluded(&EventKind::InstallAdded, "pkg"));

    let mode_only = WatchGuard {
        excluded_mode: Some(ExcludedMode::Ignore),
        ..WatchGuard::default()
    };
    assert_eq!(
        mode_only.applied_to(&current),
        EventSettings {
            excluded_mode: ExcludedMode::Ignore,
            ..current.clone()
        }
    );
}

#[test]
fn settings_without_an_excluded_mode_decode_to_log_and_ignore_round_trips() {
    assert_eq!(EventSettings::default().excluded_mode, ExcludedMode::Log);
    for old in [
        "{}",
        r#"{"kinds":{"install_added":{"enabled":true,"criticality":"Event"}}}"#,
        r#"{"schema_version":3,"kinds":{},"exclusions":{"network_throughput":[{"app_identity_id":"app-1","label":"One"}]}}"#,
    ] {
        let decoded: EventSettings = serde_json::from_str(old).expect("decode");
        assert_eq!(decoded.excluded_mode, ExcludedMode::Log, "{old}");
    }
    let default_json = serde_json::to_string(&EventSettings::default()).expect("encode");
    assert!(
        !default_json.contains("excluded_mode"),
        "the default mode is not written"
    );

    let ignore = EventSettings {
        excluded_mode: ExcludedMode::Ignore,
        ..EventSettings::default()
    };
    assert_round_trip(&ignore);
    let json = serde_json::to_string(&ignore).expect("encode");
    assert!(json.contains(r#""excluded_mode":"Ignore""#), "{json}");
    let back: EventSettings = serde_json::from_str(&json).expect("decode");
    assert_eq!(back.excluded_mode, ExcludedMode::Ignore);
    assert_eq!(
        serde_json::from_str::<EventSettings>(r#"{"excluded_mode":"Log"}"#)
            .expect("decode")
            .excluded_mode,
        ExcludedMode::Log
    );
}

#[test]
fn criticality_orders_and_tracks_read_state() {
    assert!(Criticality::Log < Criticality::Event);
    assert!(Criticality::Event < Criticality::Notify);
    assert!(Criticality::Notify < Criticality::Alert);
    assert!(Criticality::ALL.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(!Criticality::Log.tracks_read_state());
    assert!(Criticality::Event.tracks_read_state());
    assert!(Criticality::Notify.tracks_read_state());
    assert!(Criticality::Alert.tracks_read_state());
}

#[test]
fn criticality_is_encoded_by_name() {
    for level in Criticality::ALL {
        assert_round_trip(&level);
        let json = serde_json::to_string(&level).expect("json");
        assert_eq!(json, format!("\"{level:?}\""));
    }
    let bytes = rmp_serde::to_vec_named(&Criticality::Notify).expect("encode");
    assert!(bytes.windows(6).any(|w| w == b"Notify"));
}

#[test]
fn tier_is_derived_from_the_namespace() {
    let read = Request::from_command(&Command::Read(ReadCommand::UnreadCount)).unwrap();
    assert_eq!(read.tier, PermissionTier::Read);
    assert_eq!(read.pillar, PILLAR);
    let configure = Request::from_command(&Command::Configure(ConfigureCommand::MarkAllRead {
        up_to_id: 1,
    }))
    .unwrap();
    assert_eq!(configure.tier, PermissionTier::Configure);
}

#[test]
fn messages_round_trip() {
    let mut query = EventListQuery::new(TimeRange::new(0, 10), 50);
    query.kinds = vec![
        EventKind::HardwareChanged(HardwareClass::Ram),
        EventKind::Other("x".into()),
    ];
    query.min_criticality = Some(Criticality::Notify);
    query.unread_only = true;
    query.before_id = Some(99);
    for command in [
        Command::Read(ReadCommand::List(query)),
        Command::Read(ReadCommand::UnreadCount),
        Command::Read(ReadCommand::Settings),
        Command::Configure(ConfigureCommand::MarkRead { ids: vec![1, 2] }),
        Command::Configure(ConfigureCommand::MarkAllRead { up_to_id: 42 }),
        Command::Configure(ConfigureCommand::SetSettings(EventSettings::default())),
        Command::Configure(ConfigureCommand::SetWatchPaths(WatchGuard::default())),
        Command::Configure(ConfigureCommand::MarkUnread { ids: vec![3, 4] }),
    ] {
        assert_round_trip(&command);
    }
    let refs = [
        SourceRef::InstallPackage { key: "k".into() },
        SourceRef::NetworkApp {
            app_identity_id: "app".into(),
        },
        SourceRef::ReachabilityTarget {
            target_id: "t".into(),
        },
        SourceRef::Alert { alert_id: 5 },
        SourceRef::Device {
            device_id: "usb:1".into(),
        },
    ];
    let records: Vec<_> = every_kind()
        .into_iter()
        .zip(refs.into_iter().cycle())
        .enumerate()
        .map(|(id, (kind, source_ref))| EventRecord {
            source_ref: Some(source_ref),
            ..record(id as i64, kind)
        })
        .collect();
    for response in [
        Response::Events(records.clone()),
        Response::UnreadCount(3),
        Response::Settings(EventSettings::default()),
        Response::Ack,
    ] {
        assert_round_trip(&response);
    }
    let json = serde_json::to_string(&records).expect("json encode");
    let back: Vec<EventRecord> = serde_json::from_str(&json).expect("json decode");
    assert_eq!(back, records);
    assert_round_trip(&Topic::Stream);
    assert_round_trip(&Topic::UnreadCount);
    assert_round_trip(&Event::Appended(records[0].clone()));
    assert_round_trip(&Event::UnreadCount(0));
    assert_round_trip(&Event::ReadStateChanged);
}

#[test]
fn list_limit_is_clamped() {
    let range = TimeRange::new(0, 1);
    assert_eq!(EventListQuery::new(range, 0).effective_limit(), 1);
    assert_eq!(
        EventListQuery::new(range, u32::MAX).effective_limit(),
        MAX_EVENTS_LIMIT
    );
}
