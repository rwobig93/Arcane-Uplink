use uplink_proto::installs::{ReliabilityEvent, ReliabilityKind};

use super::*;
use crate::features::installs::lib::fixtures::reliability;

fn record(kind: ReliabilityKind, app: &str, details: &[(&str, &str)]) -> ReliabilityEvent {
    let mut event = reliability(0);
    event.kind = kind;
    event.app_name = app.into();
    event.details = details
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    event
}

fn cause(event: &ReliabilityEvent) -> LikelyCause {
    LikelyCause::for_event(event).expect("a cause")
}

fn terms(cause: &LikelyCause) -> Vec<(String, bool)> {
    cause
        .search
        .terms
        .iter()
        .map(|t| (t.text.clone(), t.quoted))
        .collect()
}

#[test]
fn an_access_violation_in_a_core_library_blames_the_application() {
    let event = record(
        ReliabilityKind::Crash,
        "widget.exe",
        &[
            ("Exception code", "0xc0000005"),
            ("Faulting module", "ntdll.dll"),
            ("Fault offset", "0x000000000009f1c4"),
        ],
    );
    let cause = cause(&event);
    assert_eq!(cause.id, "module.core-library");
    assert_eq!(cause.confidence, Confidence::Medium);
    assert!(cause.headline.contains("Windows core library"));
    assert!(cause.steps.iter().any(|s| s.contains("Update or repair")));
    assert!(cause
        .steps
        .iter()
        .any(|s| s.contains("Windows Memory Diagnostic")));
    assert_eq!(
        terms(&cause),
        vec![
            ("widget".to_owned(), true),
            ("0xC0000005".to_owned(), true),
            ("ntdll.dll".to_owned(), true),
            ("STATUS_ACCESS_VIOLATION".to_owned(), false),
        ]
    );
}

#[test]
fn a_foreign_library_is_reported_as_a_loaded_component() {
    let event = record(
        ReliabilityKind::Crash,
        "widget.exe",
        &[
            ("Exception code", "c0000005"),
            ("Faulting module", "overlay64.dll"),
        ],
    );
    let cause = cause(&event);
    assert_eq!(cause.id, "module.loaded-component");
    assert!(cause.headline.contains("overlay64.dll"));
}

#[test]
fn a_driver_module_points_at_the_driver() {
    let event = record(
        ReliabilityKind::Crash,
        "game.exe",
        &[("Faulting module", "nvlddmkm.sys")],
    );
    let cause = cause(&event);
    assert_eq!(cause.id, "module.driver");
    assert!(cause.steps.iter().any(|s| s.contains("Update the driver")));
}

#[test]
fn a_plain_access_violation_uses_the_exception_table() {
    let event = record(
        ReliabilityKind::Crash,
        "widget.exe",
        &[("Exception code", "0xC0000005")],
    );
    let cause = cause(&event);
    assert_eq!(cause.id, "code.exception");
    assert!(cause.headline.starts_with("STATUS_ACCESS_VIOLATION"));
}

#[test]
fn a_dotnet_crash_names_the_exception_type() {
    let mut event = record(
        ReliabilityKind::Crash,
        "app.exe",
        &[("Exception code", "0xe0434352")],
    );
    event.provider = ".NET Runtime".into();
    event.message = Some("Exception Info: System.InvalidOperationException\n at X".into());
    let cause = cause(&event);
    assert_eq!(cause.id, "context.dotnet-unhandled");
    assert!(cause.headline.contains("System.InvalidOperationException"));
    assert!(terms(&cause).contains(&("System.InvalidOperationException".to_owned(), false)));
}

#[test]
fn an_idle_window_hang_says_the_ui_thread_was_blocked() {
    let event = record(
        ReliabilityKind::Hang,
        "widget.exe",
        &[("Hang type", "Top level window is idle")],
    );
    let cause = cause(&event);
    assert_eq!(cause.id, "kind.hang-ui-blocked");
    assert!(cause.headline.contains("stopped processing messages"));
}

#[test]
fn a_named_bugcheck_is_high_confidence_and_searchable() {
    for code in ["0x00000133 (0x0, 0x1, 0x0, 0x0)", "0x133", "133"] {
        let event = record(
            ReliabilityKind::SystemCrash,
            "System",
            &[("Bugcheck code", code), ("Bugcheck parameter 1", "0x0")],
        );
        let cause = cause(&event);
        assert_eq!(cause.id, "code.bugcheck", "{code}");
        assert_eq!(cause.confidence, Confidence::High);
        assert!(cause.headline.starts_with("DPC_WATCHDOG_VIOLATION"));
        assert_eq!(
            terms(&cause),
            vec![
                ("DPC_WATCHDOG_VIOLATION".to_owned(), false),
                ("0x133".to_owned(), false),
                ("windows stop code".to_owned(), false),
            ]
        );
    }
}

#[test]
fn a_kernel_power_record_with_a_bugcheck_uses_the_code_not_the_power_text() {
    let event = record(
        ReliabilityKind::UnexpectedShutdown,
        "System",
        &[("Bugcheck code", "0xD1")],
    );
    assert_eq!(cause(&event).id, "code.bugcheck");
}

#[test]
fn an_unexpected_shutdown_without_a_bugcheck_suggests_power_or_hardware() {
    let event = record(ReliabilityKind::UnexpectedShutdown, "System", &[]);
    let cause = cause(&event);
    assert_eq!(cause.id, "kind.power-loss");
    assert!(cause
        .steps
        .iter()
        .any(|s| s.contains("Windows Memory Diagnostic")));
}

#[test]
fn service_update_and_installer_codes_resolve() {
    let service = record(
        ReliabilityKind::ServiceFailure,
        "Contoso Updater Service",
        &[
            ("Service", "Contoso Updater Service"),
            ("Error code", "1053"),
        ],
    );
    let found = cause(&service);
    assert_eq!(found.id, "code.service-error");
    assert_eq!(found.confidence, Confidence::High);
    assert_eq!(
        terms(&found),
        vec![
            ("Contoso Updater Service".to_owned(), true),
            ("error".to_owned(), false),
            ("1053".to_owned(), false),
            ("ERROR_SERVICE_REQUEST_TIMEOUT".to_owned(), false),
            ("windows service".to_owned(), false),
        ]
    );

    let update = record(
        ReliabilityKind::UpdateFailure,
        "KB1",
        &[("Error code", "0x80073d02")],
    );
    let found = cause(&update);
    assert_eq!(found.id, "code.update-error");
    assert_eq!(
        terms(&found),
        vec![
            ("0x80073D02".to_owned(), false),
            ("ERROR_PACKAGES_IN_USE".to_owned(), false),
            ("windows update".to_owned(), false),
        ]
    );

    let mut msi = record(
        ReliabilityKind::InstallFailure,
        "Widget",
        &[("Error", "Installation failed.")],
    );
    msi.message = Some("Product: Widget -- Error 1618.".into());
    let found = cause(&msi);
    assert_eq!(found.id, "code.installer-error");
    assert_eq!(
        terms(&found),
        vec![
            ("msi error".to_owned(), false),
            ("1618".to_owned(), false),
            ("Widget".to_owned(), true),
        ]
    );
}

#[test]
fn hardware_and_disk_records_get_kind_level_causes() {
    let corrected = record(
        ReliabilityKind::HardwareError,
        "WHEA",
        &[("Severity", "Corrected"), ("Component", "Memory")],
    );
    assert_eq!(cause(&corrected).id, "kind.hardware-corrected");
    let disk = record(
        ReliabilityKind::DiskError,
        "disk",
        &[("Device", "\\Device\\Harddisk0\\DR0")],
    );
    let found = cause(&disk);
    assert_eq!(found.id, "kind.disk-error");
    assert!(terms(&found).iter().all(|(t, _)| !t.contains('\\')));
}

#[test]
fn linux_oom_names_the_process() {
    let event = record(
        ReliabilityKind::OutOfMemory,
        "java",
        &[
            ("Process", "java"),
            ("Result", "oom-kill"),
            ("Limit", "Memory cgroup"),
            ("Process id", "4242"),
        ],
    );
    let cause = cause(&event);
    assert_eq!(cause.id, "kind.oom-linux");
    assert!(cause.headline.contains("java"));
    assert!(cause.steps.iter().any(|s| s.contains("swap")));
    assert!(terms(&cause).iter().all(|(t, _)| !t.contains("4242")));
}

#[test]
fn a_failed_unit_with_a_known_exit_status_is_high_confidence() {
    let event = record(
        ReliabilityKind::ServiceFailure,
        "backup.service",
        &[
            ("Unit", "backup.service"),
            ("Result", "exit-code"),
            ("Exit code", "exited"),
            ("Exit status", "203/EXEC"),
        ],
    );
    let cause = cause(&event);
    assert_eq!(cause.id, "code.unit-exit-status");
    assert_eq!(cause.confidence, Confidence::High);
    assert!(cause.explanation.contains("ExecStart="));
    assert_eq!(
        terms(&cause),
        vec![
            ("backup".to_owned(), true),
            ("status=203/EXEC systemd".to_owned(), false)
        ]
    );
}

#[test]
fn a_linux_crash_signal_builds_a_coredump_search_without_machine_details() {
    let event = record(
        ReliabilityKind::Crash,
        "crashy",
        &[
            ("Signal", "SIGSEGV"),
            ("Unit", "user@1000.service"),
            ("Process id", "4242"),
            ("User id", "1000"),
            ("Command line", "/home/rick/bin/crashy --serve"),
            ("Core file", "/var/lib/systemd/coredump/core.crashy"),
        ],
    );
    let cause = cause(&event);
    assert_eq!(cause.id, "code.signal");
    assert_eq!(cause.confidence, Confidence::Medium);
    let all = terms(&cause);
    assert_eq!(all[0], ("user".to_owned(), true));
    assert!(all.contains(&("SIGSEGV".to_owned(), false)));
    for (text, _) in &all {
        for private in ["4242", "1000", "rick", "/", "\\"] {
            assert!(!text.contains(private), "{text} leaks {private}");
        }
    }
}

#[test]
fn a_windows_record_never_leaks_paths_into_terms() {
    let mut event = record(
        ReliabilityKind::Crash,
        "C:\\Users\\rick\\widget.exe",
        &[
            ("Exception code", "0xc0000005"),
            ("Faulting module", "C:\\Users\\rick\\x\\mod.dll"),
        ],
    );
    event.exe_path = Some("C:\\Users\\rick\\widget.exe".into());
    for (text, _) in terms(&cause(&event)) {
        assert!(!text.contains('\\') && !text.contains("rick"), "{text}");
    }
}

#[test]
fn terms_are_capped() {
    let mut event = record(
        ReliabilityKind::Crash,
        "widget.exe",
        &[
            ("Exception code", "0xe0434352"),
            ("Faulting module", "overlay64.dll"),
        ],
    );
    event.provider = ".NET Runtime".into();
    event.message = Some("Exception Info: System.Exception".into());
    assert!(cause(&event).search.terms.len() <= search::MAX_TERMS);
}

#[test]
fn unknown_codes_never_produce_a_named_cause() {
    let crash = record(
        ReliabilityKind::Crash,
        "widget.exe",
        &[("Exception code", "0xc1234567")],
    );
    assert!(LikelyCause::for_event(&crash).is_none());
    let stop = record(
        ReliabilityKind::SystemCrash,
        "System",
        &[("Bugcheck code", "0x99999")],
    );
    assert!(LikelyCause::for_event(&stop).is_none());
    let update = record(
        ReliabilityKind::UpdateFailure,
        "KB",
        &[("Error code", "0x80070bad")],
    );
    assert!(LikelyCause::for_event(&update).is_none());
    let bare = record(ReliabilityKind::Crash, "widget.exe", &[]);
    assert!(LikelyCause::for_event(&bare).is_none());
}

#[test]
fn a_windows_record_on_a_linux_client_still_uses_the_windows_rules() {
    // The engine reads detail keys only, so the platform it runs on does not matter.
    let event = record(
        ReliabilityKind::Crash,
        "widget.exe",
        &[("Exception code", "0xc0000374")],
    );
    assert_eq!(cause(&event).id, "code.exception");
}

#[test]
fn every_rule_id_is_unique() {
    let mut ids: Vec<_> = rules::RULES.iter().map(|r| r.id).collect();
    ids.sort_unstable();
    let before = ids.len();
    ids.dedup();
    assert_eq!(before, ids.len());
}
