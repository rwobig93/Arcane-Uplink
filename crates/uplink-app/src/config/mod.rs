//! Persisted UI configuration shared by every window.

mod model;
mod store;
mod ui_state;
mod window_state;

pub use ui_state::keys;
pub use window_state::{Anchor, Placement, WindowGeometry, WindowPlacement, WindowSample};

use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use iced::futures::{stream, Stream};
use iced::Subscription;
use tokio::sync::watch;

pub use crate::format::time::ClockStyle;
pub use model::{
    BackgroundSpeed, ClickTarget, ControlFill, EffectsTier, HomeLocation, NetworkRateUnit,
    ReducedMotion, Renderer, TitleBar, TrayBadgeColours, UiConfig, CONFIG_VERSION,
};
pub use store::{ConfigStore, FILE_NAME};

const WRITE_DEBOUNCE: Duration = Duration::from_millis(300);

/// Broadcast to every window after the configuration changes.
#[derive(Debug, Clone)]
pub struct ConfigChanged(pub Arc<UiConfig>);

struct Shared {
    config: Mutex<UiConfig>,
    store: Option<ConfigStore>,
    writer: Mutex<Option<Sender<()>>>,
    write: Mutex<()>,
    /// Whether the last save failed.
    failing: watch::Sender<bool>,
}

/// Cheaply cloneable handle to the live configuration. Changes are written
/// to disk by a background thread after a short quiet period.
#[derive(Clone)]
pub struct ConfigHandle {
    shared: Arc<Shared>,
}

impl ConfigHandle {
    /// Loads from the default location; falls back to an in-memory
    /// configuration when no config directory exists.
    pub fn load() -> Self {
        match ConfigStore::default_location() {
            Some(store) => Self::for_app(store, WRITE_DEBOUNCE),
            None => Self::from_parts(UiConfig::default(), None, WRITE_DEBOUNCE),
        }
    }

    /// Like [`Self::with_store`], but a new install starts with the per-core section open.
    fn for_app(store: ConfigStore, debounce: Duration) -> Self {
        // Checked before loading, which renames a corrupt file away. The stored flag cannot
        // tell "never touched" from "closed", so only a missing file may open the section.
        let new_install = matches!(store.path().try_exists(), Ok(false));
        let mut config = store.load();
        if new_install {
            config.set_ui_state_bool(keys::RESOURCES_LIVE_CORES_OPEN, true, false);
        }
        Self::from_parts(config, Some(store), debounce)
    }

    pub fn with_store(store: ConfigStore, debounce: Duration) -> Self {
        let config = store.load();
        Self::from_parts(config, Some(store), debounce)
    }

    fn from_parts(config: UiConfig, store: Option<ConfigStore>, debounce: Duration) -> Self {
        let has_store = store.is_some();
        let shared = Arc::new(Shared {
            config: Mutex::new(config),
            store,
            writer: Mutex::new(None),
            write: Mutex::new(()),
            failing: watch::Sender::new(false),
        });
        if has_store {
            let (tx, rx) = mpsc::channel::<()>();
            *lock(&shared.writer) = Some(tx);
            // Weak so the thread does not keep the config alive; it exits
            // once every handle is dropped.
            let weak = Arc::downgrade(&shared);
            thread::spawn(move || {
                while rx.recv().is_ok() {
                    while rx.recv_timeout(debounce).is_ok() {}
                    let Some(shared) = weak.upgrade() else { return };
                    shared.write_now();
                }
            });
        }
        Self { shared }
    }

    pub fn get(&self) -> UiConfig {
        lock(&self.shared.config).clone()
    }

    /// Applies `change`, schedules a write, and returns the message to
    /// broadcast. Returns `None` when nothing changed.
    pub fn update(&self, change: impl FnOnce(&mut UiConfig)) -> Option<ConfigChanged> {
        let snapshot = {
            let mut config = lock(&self.shared.config);
            let before = config.clone();
            change(&mut config);
            if *config == before {
                return None;
            }
            config.clone()
        };
        if let Some(tx) = lock(&self.shared.writer).as_ref() {
            let _ = tx.send(());
        }
        Some(ConfigChanged(Arc::new(snapshot)))
    }

    /// Yields when saving starts to fail; further failures stay silent until a save succeeds.
    pub fn save_failures(&self) -> Subscription<()> {
        Subscription::run_with(SaveFailures(self.clone()), SaveFailures::stream)
    }

    /// Writes the current configuration immediately.
    pub fn flush(&self) {
        self.shared.write_now();
    }
}

impl Shared {
    /// Snapshot and save happen under one lock, so concurrent writers land in order and the file
    /// always holds the newest snapshot.
    fn write_now(&self) {
        let Some(store) = &self.store else { return };
        let _writing = lock(&self.write);
        let snapshot = lock(&self.config).clone();
        let saved = store.save(&snapshot);
        if let Err(err) = &saved {
            tracing::error!(path = %store.path().display(), %err, "failed to save ui config");
        }
        let failed = saved.is_err();
        self.failing
            .send_if_modified(|failing| std::mem::replace(failing, failed) != failed);
    }
}

/// Subscription identity of one configuration.
struct SaveFailures(ConfigHandle);

impl SaveFailures {
    fn stream(&self) -> impl Stream<Item = ()> {
        let mut failing = self.0.shared.failing.subscribe();
        // A save that failed before anyone listened is still reported.
        if *failing.borrow() {
            failing.mark_changed();
        }
        stream::unfold(failing, |mut failing| async move {
            loop {
                failing.changed().await.ok()?;
                if *failing.borrow_and_update() {
                    return Some(((), failing));
                }
            }
        })
    }
}

impl std::hash::Hash for SaveFailures {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.0.shared).hash(state);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("uplink-config-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn defaults() {
        let config = UiConfig::default();
        assert_eq!(config.theme_id, "glass");
        assert_eq!(config.title_bar, TitleBar::Themed);
        assert_eq!(config.click_target, ClickTarget::Events);
        assert_eq!(config.renderer, Renderer::Auto);
    }

    #[test]
    fn missing_file_yields_defaults() {
        let dir = scratch("missing");
        let store = ConfigStore::new(dir.join(FILE_NAME));
        assert_eq!(store.load(), UiConfig::default());
    }

    fn cores_open(handle: &ConfigHandle) -> bool {
        handle
            .get()
            .ui_state_bool(keys::RESOURCES_LIVE_CORES_OPEN, false)
    }

    #[test]
    fn a_new_install_opens_the_cores_until_they_are_closed() {
        let dir = scratch("new-install");
        let store = ConfigStore::new(dir.join(FILE_NAME));
        let handle = ConfigHandle::for_app(store.clone(), Duration::from_millis(10));
        assert!(cores_open(&handle));
        handle.update(|c| c.set_ui_state_bool(keys::RESOURCES_LIVE_CORES_OPEN, false, false));
        handle.flush();
        assert!(!cores_open(&ConfigHandle::for_app(
            store,
            Duration::from_millis(10)
        )));
    }

    #[test]
    fn an_existing_or_corrupt_file_keeps_the_cores_closed() {
        for (name, contents) in [
            ("existing-closed", &br#"{"theme_id":"x"}"#[..]),
            ("corrupt-closed", b"{ not json"),
        ] {
            let path = scratch(name).join(FILE_NAME);
            fs::write(&path, contents).unwrap();
            let handle = ConfigHandle::for_app(ConfigStore::new(path), Duration::from_millis(10));
            assert!(!cores_open(&handle), "{name}");
        }
    }

    #[test]
    fn corrupt_file_recovers_and_is_kept() {
        let dir = scratch("corrupt");
        let path = dir.join(FILE_NAME);
        fs::write(&path, b"{ not json").unwrap();
        let store = ConfigStore::new(path.clone());
        assert_eq!(store.load(), UiConfig::default());
        assert!(!path.exists());
        assert_eq!(fs::read(dir.join("ui.json.bad")).unwrap(), b"{ not json");
    }

    #[test]
    fn an_unknown_value_keeps_the_other_settings() {
        let dir = scratch("unknown-value");
        let path = dir.join(FILE_NAME);
        let written = br#"{"theme_id":"x","title_bar":"floating","sidebar_collapsed":true}"#;
        fs::write(&path, written).unwrap();
        let loaded = ConfigStore::new(path.clone()).load();
        assert_eq!(loaded.theme_id, "x");
        assert!(loaded.sidebar_collapsed);
        assert_eq!(loaded.title_bar, TitleBar::Themed);
        assert_eq!(fs::read(dir.join("ui.json.bad")).unwrap(), written);
        assert!(path.exists());
    }

    #[test]
    fn the_bad_copy_holds_what_the_next_save_replaces() {
        let dir = scratch("bad-before-save");
        let path = dir.join(FILE_NAME);
        let written = br#"{"theme_id":"x","renderer":7}"#;
        fs::write(&path, written).unwrap();
        let handle = ConfigHandle::with_store(ConfigStore::new(path), Duration::from_secs(60));
        assert_eq!(fs::read(dir.join("ui.json.bad")).unwrap(), written);
        handle.update(|c| c.sidebar_collapsed = true);
        handle.flush();
        assert_eq!(fs::read(dir.join("ui.json.bad")).unwrap(), written);
    }

    #[test]
    fn a_failed_save_is_reported_once_until_one_succeeds() {
        use iced::futures::{FutureExt, StreamExt};

        let dir = scratch("save-fails");
        // A file where the folder should be, so nothing can be written below it.
        let blocker = dir.join("blocker");
        fs::write(&blocker, b"").unwrap();
        let handle = ConfigHandle::with_store(
            ConfigStore::new(blocker.join(FILE_NAME)),
            Duration::from_secs(60),
        );
        handle.flush();
        let watched = SaveFailures(handle.clone());
        let mut failures = Box::pin(watched.stream());
        assert_eq!(failures.next().now_or_never(), Some(Some(())));
        handle.flush();
        assert_eq!(
            failures.next().now_or_never(),
            None,
            "one report per streak"
        );

        fs::remove_file(&blocker).unwrap();
        handle.flush();
        assert_eq!(failures.next().now_or_never(), None);
        fs::remove_dir_all(&blocker).unwrap();
        fs::write(&blocker, b"").unwrap();
        handle.flush();
        assert_eq!(failures.next().now_or_never(), Some(Some(())));
    }

    #[test]
    fn round_trip() {
        let dir = scratch("roundtrip");
        let store = ConfigStore::new(dir.join(FILE_NAME));
        let config = UiConfig {
            theme_id: "midnight".into(),
            title_bar: TitleBar::System,
            overview_disk: Some("C:\\".into()),
            system_notifications: false,
            home_location: Some(HomeLocation {
                lat: 1.5,
                lon: -2.5,
            }),
            ..UiConfig::default()
        };
        store.save(&config).unwrap();
        assert_eq!(store.load(), config);
    }

    #[test]
    fn unknown_fields_ignored() {
        let dir = scratch("unknown");
        let path = dir.join(FILE_NAME);
        fs::write(&path, br#"{"theme_id":"x","future_field":{"a":1}}"#).unwrap();
        let loaded = ConfigStore::new(path).load();
        assert_eq!(loaded.theme_id, "x");
        assert_eq!(loaded.title_bar, TitleBar::Themed);
        assert!(loaded.system_notifications);
    }

    #[test]
    fn smooth_chart_scroll_defaults_on_and_round_trips_off() {
        let dir = scratch("smooth-scroll");
        let path = dir.join(FILE_NAME);
        fs::write(&path, br#"{"theme_id":"x"}"#).unwrap();
        let store = ConfigStore::new(path);
        assert!(store.load().smooth_chart_scroll);
        let off = UiConfig {
            smooth_chart_scroll: false,
            ..UiConfig::default()
        };
        store.save(&off).unwrap();
        assert!(!store.load().smooth_chart_scroll);
    }

    #[test]
    fn time_zone_defaults_to_system_for_an_older_file_and_round_trips() {
        let dir = scratch("time-zone");
        let path = dir.join(FILE_NAME);
        fs::write(&path, br#"{"version":1,"theme_id":"x"}"#).unwrap();
        let store = ConfigStore::new(path);
        assert_eq!(store.load().time_zone, None);
        let berlin = UiConfig {
            time_zone: Some("Europe/Berlin".into()),
            ..UiConfig::default()
        };
        store.save(&berlin).unwrap();
        assert_eq!(store.load().time_zone.as_deref(), Some("Europe/Berlin"));
    }

    #[test]
    fn time_format_defaults_to_24_hour_for_an_older_file_and_round_trips() {
        let dir = scratch("time-format");
        let path = dir.join(FILE_NAME);
        fs::write(&path, br#"{"version":1,"theme_id":"x"}"#).unwrap();
        let store = ConfigStore::new(path);
        assert_eq!(store.load().time_format, ClockStyle::H24);
        let twelve = UiConfig {
            time_format: ClockStyle::H12,
            ..UiConfig::default()
        };
        store.save(&twelve).unwrap();
        assert_eq!(store.load().time_format, ClockStyle::H12);
    }

    #[test]
    fn run_elevated_defaults_off_for_an_older_file_and_round_trips_on() {
        let dir = scratch("run-elevated");
        let path = dir.join(FILE_NAME);
        fs::write(&path, br#"{"version":1,"theme_id":"x","renderer":"gpu"}"#).unwrap();
        let store = ConfigStore::new(path);
        assert!(!UiConfig::default().run_elevated);
        assert!(!store.load().run_elevated);
        let on = UiConfig {
            run_elevated: true,
            ..UiConfig::default()
        };
        store.save(&on).unwrap();
        assert!(store.load().run_elevated);
    }

    #[test]
    fn restart_after_update_defaults_on_for_an_older_file_and_round_trips_off() {
        let dir = scratch("restart-after-update");
        let path = dir.join(FILE_NAME);
        fs::write(&path, br#"{"version":1,"theme_id":"x","renderer":"gpu"}"#).unwrap();
        let store = ConfigStore::new(path);
        assert!(store.load().restart_after_update);
        let off = UiConfig {
            restart_after_update: false,
            ..UiConfig::default()
        };
        store.save(&off).unwrap();
        assert!(!store.load().restart_after_update);
    }

    #[test]
    fn show_window_at_sign_in_defaults_off_for_an_older_file_and_round_trips_on() {
        let dir = scratch("show-window-at-sign-in");
        let path = dir.join(FILE_NAME);
        fs::write(&path, br#"{"version":1,"theme_id":"x","renderer":"gpu"}"#).unwrap();
        let store = ConfigStore::new(path);
        assert!(!UiConfig::default().show_window_at_sign_in);
        assert!(!store.load().show_window_at_sign_in);
        let on = UiConfig {
            show_window_at_sign_in: true,
            ..UiConfig::default()
        };
        store.save(&on).unwrap();
        assert!(store.load().show_window_at_sign_in);
    }

    #[test]
    fn background_speed_defaults_and_round_trips_each_level() {
        let dir = scratch("background-speed");
        let path = dir.join(FILE_NAME);
        fs::write(&path, br#"{"theme_id":"x"}"#).unwrap();
        let store = ConfigStore::new(path.clone());
        assert_eq!(store.load().background_speed, BackgroundSpeed::Normal);
        for (level, name) in [
            (BackgroundSpeed::None, "none"),
            (BackgroundSpeed::Slow, "slow"),
            (BackgroundSpeed::Normal, "default"),
            (BackgroundSpeed::Fast, "fast"),
        ] {
            let config = UiConfig {
                background_speed: level,
                ..UiConfig::default()
            };
            store.save(&config).unwrap();
            let raw = fs::read_to_string(&path).unwrap();
            assert!(
                raw.contains(&format!("\"background_speed\": \"{name}\""))
                    || raw.contains(&format!("\"background_speed\":\"{name}\"")),
                "{raw}"
            );
            assert_eq!(store.load().background_speed, level);
        }
    }

    #[test]
    fn control_fill_defaults_and_round_trips_each_level() {
        let dir = scratch("control-fill");
        let path = dir.join(FILE_NAME);
        fs::write(&path, br#"{"theme_id":"x"}"#).unwrap();
        let store = ConfigStore::new(path.clone());
        assert_eq!(store.load().control_fill, ControlFill::Normal);
        for (level, name, alpha) in [
            (ControlFill::Glassy, "glassy", 0.4),
            (ControlFill::Normal, "default", 0.6),
            (ControlFill::Solid, "solid", 0.88),
        ] {
            let config = UiConfig {
                control_fill: level,
                ..UiConfig::default()
            };
            store.save(&config).unwrap();
            let raw = fs::read_to_string(&path).unwrap();
            assert!(
                raw.contains(&format!("\"control_fill\": \"{name}\""))
                    || raw.contains(&format!("\"control_fill\":\"{name}\"")),
                "{raw}"
            );
            assert_eq!(store.load().control_fill, level);
            assert_eq!(level.alpha(), alpha);
        }
    }

    #[test]
    fn tray_badge_colours_defaults_and_round_trips() {
        let dir = scratch("tray-badge-colours");
        let path = dir.join(FILE_NAME);
        fs::write(&path, br#"{"theme_id":"x"}"#).unwrap();
        let store = ConfigStore::new(path.clone());
        assert_eq!(store.load().tray_badge_colours, TrayBadgeColours::Theme);
        for (value, name) in [
            (TrayBadgeColours::Theme, "theme"),
            (TrayBadgeColours::HighContrast, "high_contrast"),
        ] {
            let config = UiConfig {
                tray_badge_colours: value,
                ..UiConfig::default()
            };
            store.save(&config).unwrap();
            let raw = fs::read_to_string(&path).unwrap();
            assert!(
                raw.contains(&format!("\"tray_badge_colours\": \"{name}\""))
                    || raw.contains(&format!("\"tray_badge_colours\":\"{name}\"")),
                "{raw}"
            );
            assert_eq!(store.load().tray_badge_colours, value);
        }
    }

    #[test]
    fn ui_state_round_trip() {
        let dir = scratch("ui-state");
        let store = ConfigStore::new(dir.join(FILE_NAME));
        let mut config = UiConfig::default();
        config.set_ui_state_bool(keys::RESOURCES_LIVE_CORES_OPEN, true, false);
        config.set_ui_state_or("a.list", vec![1, 2], vec![]);
        store.save(&config).unwrap();
        let loaded = store.load();
        assert_eq!(loaded, config);
        assert!(loaded.ui_state_bool(keys::RESOURCES_LIVE_CORES_OPEN, false));
        assert_eq!(loaded.ui_state::<Vec<i32>>("a.list"), Some(vec![1, 2]));
    }

    #[test]
    fn a_default_on_flag_is_stored_only_when_off() {
        let key = "a.default_on";
        let mut config = UiConfig::default();
        assert!(config.ui_state_bool(key, true));
        config.set_ui_state_bool(key, false, true);
        assert!(!config.ui_state_bool(key, true));
        config.set_ui_state_bool(key, true, true);
        assert!(config.ui_state.is_empty());
    }

    #[test]
    fn ui_state_absent_key_returns_default() {
        let config = UiConfig::default();
        assert!(config.ui_state_bool("missing", true));
        assert!(!config.ui_state_bool("missing", false));
        assert_eq!(config.ui_state::<String>("missing"), None);
    }

    #[test]
    fn ui_state_default_value_removes_key() {
        let mut config = UiConfig::default();
        config.set_ui_state_bool("k", true, false);
        assert!(config.ui_state.contains_key("k"));
        config.set_ui_state_bool("k", false, false);
        assert!(config.ui_state.is_empty());
    }

    #[test]
    fn ui_state_unknown_keys_survive_load() {
        let dir = scratch("ui-state-unknown");
        let path = dir.join(FILE_NAME);
        fs::write(&path, br#"{"ui_state":{"future.key":{"a":1},"b":true}}"#).unwrap();
        let store = ConfigStore::new(path);
        let loaded = store.load();
        assert!(loaded.ui_state_bool("b", false));
        store.save(&loaded).unwrap();
        assert_eq!(
            store.load().ui_state.get("future.key"),
            loaded.ui_state.get("future.key")
        );
        assert!(store.load().ui_state.contains_key("future.key"));
    }

    #[test]
    fn config_without_ui_state_loads() {
        let dir = scratch("ui-state-old");
        let path = dir.join(FILE_NAME);
        fs::write(&path, br#"{"theme_id":"x"}"#).unwrap();
        let loaded = ConfigStore::new(path).load();
        assert_eq!(loaded.theme_id, "x");
        assert!(loaded.ui_state.is_empty());
    }

    #[test]
    fn update_notifies_and_persists() {
        let dir = scratch("update");
        let store = ConfigStore::new(dir.join(FILE_NAME));
        let handle = ConfigHandle::with_store(store.clone(), Duration::from_millis(10));
        let changed = handle.update(|c| c.sidebar_collapsed = true).unwrap();
        assert!(changed.0.sidebar_collapsed);
        assert!(handle.update(|c| c.sidebar_collapsed = true).is_none());
        handle.flush();
        assert!(store.load().sidebar_collapsed);
    }

    #[test]
    fn concurrent_writes_keep_the_last_snapshot_and_leave_no_temp_files() {
        let dir = scratch("concurrent");
        let store = ConfigStore::new(dir.join(FILE_NAME));
        let handle = ConfigHandle::with_store(store.clone(), Duration::from_millis(1));
        let workers: Vec<_> = (0..8)
            .map(|worker| {
                let handle = handle.clone();
                thread::spawn(move || {
                    for round in 0..25 {
                        handle.update(|c| c.theme_id = format!("t{worker}-{round}"));
                        handle.flush();
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        thread::sleep(Duration::from_millis(100));
        handle.flush();
        assert_eq!(store.load(), handle.get());
        let stray: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name() != FILE_NAME)
            .collect();
        assert!(stray.is_empty(), "{stray:?}");
    }
}
