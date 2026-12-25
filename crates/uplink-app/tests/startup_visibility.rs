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
    assert!(StartupPlan::compute(args(&[]), false, false, true).show_main);
    assert!(StartupPlan::compute(args(&[]), false, false, false).show_main);
}

#[test]
fn autostart_stays_hidden_with_a_tray() {
    assert!(!StartupPlan::compute(args(&["--autostart"]), false, false, true).show_main);
    assert!(
        StartupPlan::compute(args(&["--autostart"]), false, false, false).show_main,
        "no tray means no way back"
    );
}

#[test]
fn update_relaunch_stays_hidden_with_a_tray() {
    assert!(!StartupPlan::compute(args(&[]), false, true, true).show_main);
    assert!(StartupPlan::compute(args(&[]), false, true, false).show_main);
}

#[test]
fn plan_covers_every_combination() {
    for case in 0..16_u8 {
        let [autostart, show_at_sign_in, update_relaunch, tray] =
            [8, 4, 2, 1].map(|bit| case & bit != 0);
        let launch = LaunchArgs {
            autostart,
            ..LaunchArgs::default()
        };
        let hidden = tray && (update_relaunch || (autostart && !show_at_sign_in));
        assert_eq!(
            StartupPlan::compute(launch, show_at_sign_in, update_relaunch, tray).show_main,
            !hidden,
            "autostart={autostart} setting={show_at_sign_in} update={update_relaunch} tray={tray}"
        );
    }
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
    assert!(!StartupPlan::compute(args(&[]), false, first, true).show_main);
    assert!(StartupPlan::compute(args(&[]), false, second, true).show_main);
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
    let revealed = APP_RS
        .split_once("if startup::plan(&self.ctx).show_main {")
        .expect("the boot path must consult the startup plan")
        .1;
    let (branch, _) = revealed.split_once('}').expect("the end of the branch");
    assert!(
        branch.contains("self.reveal_main()"),
        "the boot path must reveal the window when the plan says so"
    );
}

/// Where a window cannot be created hidden, the plan has to be known before one is opened.
#[test]
fn boot_path_asks_the_plan_before_opening_a_window_that_cannot_be_hidden() {
    let new = APP_RS
        .split_once("fn new(boot: Boot")
        .expect("the shell constructor")
        .1;
    let position = |needle: &str| {
        new.find(needle)
            .unwrap_or_else(|| panic!("{needle} is missing"))
    };
    let tray = position("(session.create_tray)(&mut ctx)");
    let plan = position("startup::plan(&ctx).show_main");
    assert!(tray < plan, "the plan depends on whether a tray exists");
    assert!(
        plan < position("window::open(settings)"),
        "a hidden start must not open the window first"
    );
    let settings = position("main_window_settings(&ctx");
    assert!(
        settings < position("widgets::Runtime::new(&ctx)"),
        "restored widgets take their transparency from the main window settings"
    );
}
