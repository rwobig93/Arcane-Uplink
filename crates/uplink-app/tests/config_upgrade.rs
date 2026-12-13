//! `ui.json` files written by released builds load into the current model without losing a
//! setting, and a file from a newer build is read but never rewritten by loading it.
#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use uplink_app::config::{
    BackgroundSpeed, ClickTarget, ClockStyle, ConfigStore, ControlFill, EffectsTier,
    NetworkRateUnit, ReducedMotion, Renderer, TitleBar, TrayBadgeColours, UiConfig, CONFIG_VERSION,
    FILE_NAME,
};

const RELEASED_V0_1_0: &str = include_str!("fixtures/released/ui-v0.1.0.json");
const RELEASED_V0_5_0: &str = include_str!("fixtures/released/ui-v0.5.0.json");

/// Scratch dirs live under the workspace `target/`.
fn scratch_store(name: &str, contents: &str) -> ConfigStore {
    let dir: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-scratch/uplink-app-config-upgrade")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(FILE_NAME);
    fs::write(&path, contents).unwrap();
    ConfigStore::new(path)
}

fn written_json(store: &ConfigStore) -> Value {
    serde_json::from_slice(&fs::read(store.path()).unwrap()).unwrap()
}

#[test]
fn released_0_1_0_config_keeps_every_setting_and_defaults_the_rest() {
    let store = scratch_store("released-0.1.0", RELEASED_V0_1_0);

    let config = store.load();
    assert_eq!(config.version, CONFIG_VERSION);
    assert_eq!(config.theme_id, "glass");
    assert_eq!(config.title_bar, TitleBar::Themed);
    assert_eq!(config.click_target, ClickTarget::Overview);
    assert_eq!(config.renderer, Renderer::Gpu);
    assert_eq!(config.network_rate_unit, NetworkRateUnit::Bits);
    assert!(config.tray_visible_confirmed);
    assert!(config.system_notifications);

    let defaults = UiConfig::default();
    assert_eq!(config.background_speed, defaults.background_speed);
    assert_eq!(config.control_fill, defaults.control_fill);
    assert_eq!(config.time_zone, defaults.time_zone);
    assert_eq!(config.corner_radius, defaults.corner_radius);
    assert_eq!(config.lookup_providers, defaults.lookup_providers);
    assert!(config.ui_state.is_empty());

    store.save(&config).unwrap();
    assert_eq!(store.load(), config);
}

#[test]
fn released_0_5_0_config_keeps_every_setting_and_round_trips() {
    let store = scratch_store("released-0.5.0", RELEASED_V0_5_0);

    let config = store.load();
    assert_eq!(config.theme_id, "neon-dusk");
    assert_eq!(config.title_bar, TitleBar::System);
    assert_eq!(config.click_target, ClickTarget::Alerts);
    assert_eq!(config.reduced_motion, ReducedMotion::Reduce);
    assert_eq!(config.renderer, Renderer::Software);
    assert_eq!(config.effects_tier, EffectsTier::Low);
    assert_eq!(config.background_speed, BackgroundSpeed::Slow);
    assert_eq!(config.control_fill, ControlFill::Solid);
    assert_eq!(config.tray_badge_colours, TrayBadgeColours::HighContrast);
    assert_eq!(config.network_rate_unit, NetworkRateUnit::Bytes);
    assert_eq!(config.overview_disk.as_deref(), Some("C:"));
    assert_eq!(
        config.home_location.as_ref().map(|home| home.lat),
        Some(52.52)
    );
    assert_eq!(config.time_zone.as_deref(), Some("Europe/Berlin"));
    assert_eq!(config.time_format, ClockStyle::H12);
    assert!(config.run_elevated);
    assert!(!config.rounded_corners);
    assert_eq!(config.corner_radius, 16);
    assert!(config.ui_state_bool("events.log.unread_only", false));
    assert!(config.ui_state_bool("resources.live.cores_open", false));

    store.save(&config).unwrap();
    assert_eq!(store.load(), config);

    // Saving adds the settings 0.5.0 did not have and changes nothing it did.
    let mut written = written_json(&store);
    let released: Value = serde_json::from_str(RELEASED_V0_5_0).unwrap();
    let written_fields = written.as_object_mut().unwrap();
    written_fields.retain(|key, _| released.get(key).is_some());
    assert_eq!(written, released);
}

#[test]
fn newer_config_is_read_but_left_untouched_on_disk() {
    let newer = RELEASED_V0_5_0.replacen(
        "\"version\": 1",
        &format!(
            "\"version\": {},\n  \"setting_from_the_future\": {{ \"a\": 1 }}",
            CONFIG_VERSION + 1
        ),
        1,
    );
    let store = scratch_store("newer", &newer);

    let config = store.load();
    assert_eq!(config.version, CONFIG_VERSION + 1);
    assert_eq!(config.theme_id, "neon-dusk");
    assert_eq!(fs::read_to_string(store.path()).unwrap(), newer);
    let mut bad = store.path().as_os_str().to_owned();
    bad.push(".bad");
    assert!(!Path::new(&bad).exists());
}
