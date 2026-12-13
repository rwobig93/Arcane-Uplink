use std::path::Path;

use serde_json::json;
use uplink_osops::scan::{BuildLimits, DirFlags, FileFlags, ScanTreeBuilder};

use super::*;

pub(super) fn volume(id: &str, kind: &str, fs: &str, total: u64, free: u64) -> Volume {
    serde_json::from_value(json!({
        "id": id,
        "label": null,
        "mount_paths": ["/data"],
        "fs_type": fs,
        "kind": kind,
        "total_bytes": total,
        "free_bytes": free,
        "available_to_user_bytes": free,
        "is_system": false,
        "read_only": false,
        "state": { "state": "ready" },
        "scan_roots": ["/data"],
    }))
    .unwrap()
}

pub(super) fn tree(unreadable: bool) -> Arc<ScanTree> {
    let mut builder = ScanTreeBuilder::new(BuildLimits::default());
    let root = builder.add_root(Path::new("/data"), "v");
    let dir = builder.add_dir(
        root,
        &uplink_osops::scan::model::units_from_str("a"),
        if unreadable {
            DirFlags::UNREADABLE
        } else {
            DirFlags::empty()
        },
    );
    builder.add_file(
        dir,
        &uplink_osops::scan::model::units_from_str("f.bin"),
        4096,
        4000,
        FileFlags::empty(),
    );
    Arc::new(builder.finish())
}

fn env(windows: bool, access: AdminAccess) -> ScanEnv {
    ScanEnv {
        windows,
        access,
        uac: UacPolicy::default(),
    }
}

fn list(volumes: Vec<Volume>) -> VolumeList {
    VolumeList {
        volumes,
        hidden_volumes: 0,
    }
}

fn model(windows: bool, access: AdminAccess, volumes: Vec<Volume>) -> StorageModel {
    let mut model = StorageModel::new(env(windows, access), SizeMode::Allocated, true, None);
    model.set_volumes(list(volumes));
    model
}

fn ntfs(id: &str) -> Volume {
    volume(id, "fixed", "NTFS", 1000, 400)
}

fn fast_plan(access: ScanApproval) -> ScanPlan {
    ScanPlan::Fast(FastScanEligibility::Eligible {
        mode: FastScanMode::Helper { approval: access },
    })
}

#[test]
fn a_walker_scan_saves_only_when_not_elevated() {
    let mut m = model(true, AdminAccess::Standard, vec![ntfs("a")]);
    m.cache_empty("a");
    let now = Instant::now();
    m.begin("a", &ScanPlan::Walker, now);
    assert!(matches!(
        m.get("a").unwrap().slot,
        ScanSlot::Scanning { .. }
    ));
    assert!(m.finished("a", tree(false), ScanReport::default(), 1));
    assert!(m.get("a").unwrap().ready().is_some());

    m.begin("a", &ScanPlan::Walker, now);
    let elevated = ScanReport {
        elevated: true,
        ..ScanReport::default()
    };
    assert!(!m.finished("a", tree(false), elevated, 2));
}

#[test]
fn a_fast_scan_waits_for_approval_then_never_saves() {
    let mut m = model(true, AdminAccess::Administrator, vec![ntfs("a")]);
    let now = Instant::now();
    m.begin("a", &fast_plan(ScanApproval::UacConsent), now);
    assert!(matches!(
        m.get("a").unwrap().slot,
        ScanSlot::AwaitingApproval
    ));
    m.progress("a", ScanProgress::default(), now);
    assert!(matches!(
        m.get("a").unwrap().slot,
        ScanSlot::Scanning {
            source: ScanSource::NtfsMft,
            ..
        }
    ));
    let report = ScanReport {
        source: ScanSource::NtfsMft,
        elevated: true,
        ..ScanReport::default()
    };
    assert!(!m.finished("a", tree(false), report, 3));
}

#[test]
fn an_in_process_fast_scan_scans_at_once() {
    let mut m = model(true, AdminAccess::Elevated, vec![ntfs("a")]);
    let plan = ScanPlan::Fast(m.get("a").unwrap().eligibility.clone());
    m.begin("a", &plan, Instant::now());
    assert!(matches!(
        m.get("a").unwrap().slot,
        ScanSlot::Scanning { .. }
    ));
}

#[test]
fn a_fallback_starts_the_walker_and_the_result_carries_the_reason() {
    let mut m = model(true, AdminAccess::Administrator, vec![ntfs("a")]);
    let now = Instant::now();
    m.begin("a", &fast_plan(ScanApproval::UacConsent), now);
    assert!(m.fall_back(
        "a",
        "Administrator approval was cancelled. Scanned normally".into(),
        now
    ));
    assert!(matches!(
        m.get("a").unwrap().slot,
        ScanSlot::Scanning {
            source: ScanSource::Walker,
            ..
        }
    ));
    // A walker scan has nothing to fall back from.
    assert!(!m.fall_back("a", "x".into(), now));
    m.finished("a", tree(false), ScanReport::default(), 1);
    let view = m.get("a").unwrap();
    let banners = banners(view, view.ready().unwrap(), &m.env);
    assert_eq!(
        banners[0].text,
        "Fast scan was not used: Administrator approval was cancelled. Scanned normally"
    );
}

#[test]
fn fallback_notes_never_say_scanned_normally_twice() {
    assert_eq!(
        fallback_note("Fast scan needs an NTFS drive"),
        "Fast scan was not used: Fast scan needs an NTFS drive. Scanned normally"
    );
    assert_eq!(
        fallback_note("The scan failed. Scanned normally"),
        "Fast scan was not used: The scan failed. Scanned normally"
    );
}

#[test]
fn cancelling_a_first_scan_leaves_it_cancelled_and_a_rescan_restores_the_result() {
    let mut m = model(false, AdminAccess::Unsupported, vec![ntfs("a")]);
    let now = Instant::now();
    m.begin("a", &ScanPlan::Walker, now);
    m.cancelled("a");
    assert!(matches!(m.get("a").unwrap().slot, ScanSlot::Cancelled));

    m.begin("a", &ScanPlan::Walker, now);
    m.finished("a", tree(false), ScanReport::default(), 1);
    m.begin("a", &ScanPlan::Walker, now);
    assert!(m.get("a").unwrap().ready().is_none());
    m.cancelled("a");
    assert!(m.get("a").unwrap().ready().is_some());
}

#[test]
fn a_second_scan_asks_to_stop_the_running_one() {
    let mut m = model(false, AdminAccess::Unsupported, vec![ntfs("a"), ntfs("b")]);
    m.begin("a", &ScanPlan::Walker, Instant::now());
    assert_eq!(
        m.request_scan("b"),
        ScanDecision::AskStopRunning("a".into())
    );
    assert_eq!(
        m.request_scan("a"),
        ScanDecision::AskStopRunning("a".into())
    );
}

#[test]
fn network_drives_need_a_confirmation_first() {
    let mut m = model(
        false,
        AdminAccess::Unsupported,
        vec![volume("net:x", "network", "cifs", 100, 50)],
    );
    assert_eq!(m.request_scan("net:x"), ScanDecision::ConfirmNetwork);
    m.confirm_network("net:x");
    assert_eq!(
        m.request_scan("net:x"),
        ScanDecision::Start(ScanPlan::Walker)
    );
}

#[test]
fn the_fast_checkbox_picks_the_source_for_eligible_volumes_only() {
    let mut m = model(
        true,
        AdminAccess::Administrator,
        vec![ntfs("a"), volume("b", "fixed", "exFAT", 100, 50)],
    );
    assert!(matches!(
        m.request_scan("a"),
        ScanDecision::Start(ScanPlan::Fast(_))
    ));
    assert_eq!(m.request_scan("b"), ScanDecision::Start(ScanPlan::Walker));
    m.fast_scan = false;
    assert_eq!(m.request_scan("a"), ScanDecision::Start(ScanPlan::Walker));
}

#[test]
fn a_removed_volume_keeps_its_result_and_says_so() {
    let mut m = model(false, AdminAccess::Unsupported, vec![ntfs("a"), ntfs("b")]);
    m.begin("a", &ScanPlan::Walker, Instant::now());
    m.finished("a", tree(false), ScanReport::default(), 1);
    m.set_volumes(list(vec![ntfs("b")]));
    let view = m.get("a").expect("kept");
    assert!(!view.present);
    let texts: Vec<_> = banners(view, view.ready().unwrap(), &m.env)
        .into_iter()
        .map(|b| b.text)
        .collect();
    assert!(texts.contains(&NOT_CONNECTED.to_string()));
    assert_eq!(
        m.request_scan("a"),
        ScanDecision::Unavailable(NOT_CONNECTED.into())
    );
    // A volume without a result disappears.
    m.set_volumes(list(vec![]));
    assert!(m.get("b").is_none());
}

#[test]
fn unaccounted_space_never_goes_negative_and_is_hidden_on_network_drives() {
    let m = model(
        false,
        AdminAccess::Unsupported,
        vec![ntfs("a"), volume("net:x", "network", "nfs", 1000, 400)],
    );
    let local = m.get("a").unwrap();
    assert_eq!(local.used(), 600);
    assert_eq!(local.unaccounted(500), Some(100));
    assert_eq!(local.unaccounted(900), Some(0));
    assert_eq!(m.get("net:x").unwrap().unaccounted(100), None);
}

#[test]
fn the_partial_banner_names_the_unaccounted_space_and_the_remedy() {
    let mut m = model(true, AdminAccess::Administrator, vec![ntfs("a")]);
    m.begin("a", &ScanPlan::Walker, Instant::now());
    m.finished("a", tree(true), ScanReport::default(), 1);
    let view = m.get("a").unwrap();
    let found = banners(view, view.ready().unwrap(), &m.env);
    assert!(found[0]
        .text
        .starts_with("Some folders could not be read ("));
    assert!(found[0].text.contains("not accounted for"));
    assert_eq!(found[0].remedy, Some(Remedy::FastScan));
}

#[test]
fn the_remedy_follows_access_eligibility_and_os() {
    let report = ScanReport::default();
    let eligible = FastScanEligibility::Eligible {
        mode: FastScanMode::Helper {
            approval: ScanApproval::UacConsent,
        },
    };
    let not = FastScanEligibility::NotEligible { reason: None };
    let windows = env(true, AdminAccess::Administrator);
    assert_eq!(
        Remedy::for_scan(&windows, &eligible, &report),
        Some(Remedy::FastScan)
    );
    assert_eq!(
        Remedy::for_scan(&windows, &not, &report),
        Some(Remedy::MeasureFolders)
    );
    let linux = env(false, AdminAccess::Unsupported);
    assert_eq!(
        Remedy::for_scan(&linux, &not, &report),
        Some(Remedy::MeasureFolders)
    );
    let elevated = env(true, AdminAccess::Elevated);
    assert_eq!(Remedy::for_scan(&elevated, &eligible, &report), None);
    let admin_scan = ScanReport {
        elevated: true,
        ..ScanReport::default()
    };
    assert_eq!(Remedy::for_scan(&windows, &eligible, &admin_scan), None);
}

#[test]
fn the_fast_checkbox_defaults_on_for_administrators_and_hints_the_prompt() {
    assert!(env(true, AdminAccess::Administrator).fast_scan_default());
    assert!(env(true, AdminAccess::Elevated).fast_scan_default());
    assert!(!env(true, AdminAccess::Standard).fast_scan_default());

    let consent = env(true, AdminAccess::Administrator).eligibility(&ntfs("a"));
    assert!(fast_scan_hint(&consent).unwrap().contains("approval"));
    let credentials = env(true, AdminAccess::Standard).eligibility(&ntfs("a"));
    assert!(fast_scan_hint(&credentials).unwrap().contains("password"));
    let in_process = env(true, AdminAccess::Elevated).eligibility(&ntfs("a"));
    assert_eq!(fast_scan_hint(&in_process), None);
}

#[test]
fn linux_never_offers_the_fast_scan() {
    let linux = env(false, AdminAccess::Unsupported);
    assert_eq!(
        linux.eligibility(&ntfs("a")),
        FastScanEligibility::NotEligible { reason: None }
    );
}

#[test]
fn several_mounts_show_the_primary_and_the_count() {
    let mut v = ntfs("a");
    v.mount_paths = vec!["/data".into(), "/data/snap".into()];
    let m = model(false, AdminAccess::Unsupported, vec![v]);
    assert_eq!(m.get("a").unwrap().mount_summary(), "/data +1 more");
    let windows = volume("c", "fixed", "NTFS", 10, 5);
    let mut windows = windows;
    windows.mount_paths = vec!["C:\\".into()];
    let m = model(true, AdminAccess::Standard, vec![windows]);
    assert_eq!(m.get("c").unwrap().mount_summary(), "C:\\");
}

#[test]
fn bars_warn_at_85_and_alarm_at_95_percent() {
    use crate::kit::chart::Tone;
    let m = model(
        false,
        AdminAccess::Unsupported,
        vec![
            volume("a", "fixed", "ext4", 100, 50),
            volume("b", "fixed", "ext4", 100, 15),
            volume("c", "fixed", "ext4", 100, 5),
        ],
    );
    assert_eq!(m.get("a").unwrap().bar_tone(), Tone::Accent);
    assert_eq!(m.get("b").unwrap().bar_tone(), Tone::Warning);
    assert_eq!(m.get("c").unwrap().bar_tone(), Tone::Danger);
}

#[test]
fn progress_percent_comes_from_records_or_used_bytes_and_stops_short_of_100() {
    let m = model(false, AdminAccess::Unsupported, vec![ntfs("a")]);
    let view = m.get("a").unwrap();
    let records = ScanProgress {
        records: Some((50, 200)),
        ..ScanProgress::default()
    };
    assert_eq!(view.percent(Some(&records)), Some(25));
    let walker = ScanProgress {
        bytes_alloc: 900,
        ..ScanProgress::default()
    };
    assert_eq!(view.percent(Some(&walker)), Some(99));
    assert_eq!(view.percent(None), None);
}

#[test]
fn saved_scans_fill_loading_slots_only() {
    let mut m = model(false, AdminAccess::Unsupported, vec![ntfs("a"), ntfs("b")]);
    m.cache_loaded("a", tree(false), ScanReport::default(), 5);
    assert!(m.get("a").unwrap().ready().is_some());
    m.cache_empty("b");
    assert!(matches!(m.get("b").unwrap().slot, ScanSlot::Idle));
    // A scan that started meanwhile is not overwritten.
    m.begin("b", &ScanPlan::Walker, Instant::now());
    m.cache_loaded("b", tree(false), ScanReport::default(), 5);
    assert!(m.get("b").unwrap().ready().is_none());
}
