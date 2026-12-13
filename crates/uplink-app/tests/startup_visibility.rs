//! The main window is created hidden and only the startup plan reveals it. The two halves work
//! as a pair: a window that starts visible flashes before an update relaunch can keep it
//! hidden, and a boot path that never reveals leaves it invisible forever.
#![allow(clippy::unwrap_used)]

use iced::window;
use uplink_app::features::Route;
use uplink_app::shell::startup::{CloseDecision, LaunchArgs, StartupPlan};

const APP_RS: &str = concat!(
    include_str!("../src/shell/app.rs"),
    include_str!("../src/shell/app/windows.rs")
);

fn args(list: &[&str]) -> LaunchArgs {
    LaunchArgs::parse(list.iter().copied())
}

#[test]
fn main_window_settings_are_always_hidden() {
    let visible = window::Settings {
        visible: true,
        ..window::Settings::default()
    };
    assert!(!StartupPlan::main_window(visible).visible);
    assert!(!StartupPlan::main_window(window::Settings::default()).visible);
}

#[test]
fn normal_launch_reveals() {
    assert!(StartupPlan::compute(args(&[]), false, true).show_main);
    assert!(StartupPlan::compute(args(&[]), false, false).show_main);
}

#[test]
fn autostart_stays_hidden_with_a_tray() {
    assert!(!StartupPlan::compute(args(&["--autostart"]), false, true).show_main);
    assert!(
        StartupPlan::compute(args(&["--autostart"]), false, false).show_main,
        "no tray means no way back"
    );
}

#[test]
fn update_relaunch_stays_hidden_with_a_tray() {
    assert!(!StartupPlan::compute(args(&[]), true, true).show_main);
    assert!(StartupPlan::compute(args(&[]), true, false).show_main);
}

#[test]
fn hidden_flag_is_consumed_once() {
    let dir = std::env::temp_dir().join(format!("uplink-app-startup-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = uplink_host::tray_settings::TraySettingsStore::in_dir(&dir);
    store.set_hidden_at_update_exit(true);
    let first = store.take_hidden_at_update_exit();
    let second = store.take_hidden_at_update_exit();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!StartupPlan::compute(args(&[]), first, true).show_main);
    assert!(StartupPlan::compute(args(&[]), second, true).show_main);
}

#[test]
fn close_hides_only_with_close_to_tray_and_a_tray() {
    assert_eq!(CloseDecision::decide(true, true), CloseDecision::HideToTray);
    assert_eq!(CloseDecision::decide(true, false), CloseDecision::Exit);
    assert_eq!(CloseDecision::decide(false, true), CloseDecision::Exit);
}

#[test]
fn route_argument_is_parsed() {
    assert_eq!(
        args(&["--route", "settings"]).route,
        Some(Route::Settings.into())
    );
}

/// Source-level pairing, as the hidden-window config bit has no runtime seam to observe.
#[test]
fn boot_path_creates_hidden_and_reveals_through_the_plan() {
    assert!(
        APP_RS.contains("visible: false"),
        "the main window must be created hidden"
    );
    assert!(
        APP_RS.contains("startup::plan(&self.ctx).show_main"),
        "the boot path must consult the startup plan"
    );
    assert!(
        APP_RS.contains("self.show_main()"),
        "the boot path must reveal the window when the plan says so"
    );
}
