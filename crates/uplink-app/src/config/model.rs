use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

use crate::format::time::ClockStyle;
use crate::scale::AppScale;
use uplink_core::{LookupKind, LookupProviders};

pub const CONFIG_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitleBar {
    #[default]
    Themed,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClickTarget {
    #[default]
    Events,
    Overview,
    Alerts,
    LastView,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReducedMotion {
    #[default]
    Auto,
    Reduce,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Renderer {
    #[default]
    Auto,
    Gpu,
    Software,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectsTier {
    #[default]
    Auto,
    Off,
    Low,
    High,
}

/// How fast the ambient background scene moves; `None` keeps it still.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundSpeed {
    None,
    Slow,
    #[default]
    #[serde(rename = "default")]
    Normal,
    Fast,
}

impl BackgroundSpeed {
    /// Scene-time multiplier applied on top of the theme and scene pace.
    pub const fn factor(self) -> f32 {
        match self {
            Self::None => 0.0,
            Self::Slow => 0.5,
            Self::Normal => 1.0,
            Self::Fast => 2.0,
        }
    }
}

/// How opaque buttons, inputs and chips are over the glass background.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlFill {
    Glassy,
    #[default]
    #[serde(rename = "default")]
    Normal,
    Solid,
}

impl ControlFill {
    pub const ALL: [Self; 3] = [Self::Glassy, Self::Normal, Self::Solid];

    /// Alpha of the control fill; themes without glass stay opaque regardless.
    pub const fn alpha(self) -> f32 {
        match self {
            Self::Glassy => 0.4,
            Self::Normal => 0.6,
            Self::Solid => 0.88,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Glassy => "Glassy",
            Self::Normal => "Default",
            Self::Solid => "Solid",
        }
    }
}

/// Colours of the unread badge on the tray icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrayBadgeColours {
    #[default]
    Theme,
    HighContrast,
}

impl TrayBadgeColours {
    pub const ALL: [Self; 2] = [Self::Theme, Self::HighContrast];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Theme => "Theme",
            Self::HighContrast => "High-contrast red",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkRateUnit {
    #[default]
    Bits,
    Bytes,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HomeLocation {
    pub lat: f64,
    pub lon: f64,
}

/// Per-user UI preferences shared by every window. Tray and widget
/// settings live in their own host files.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub version: u32,
    pub theme_id: String,
    pub title_bar: TitleBar,
    pub click_target: ClickTarget,
    pub reduced_motion: ReducedMotion,
    pub renderer: Renderer,
    pub effects_tier: EffectsTier,
    pub background_speed: BackgroundSpeed,
    pub control_fill: ControlFill,
    pub tray_badge_colours: TrayBadgeColours,
    pub network_rate_unit: NetworkRateUnit,
    pub overview_disk: Option<String>,
    pub sidebar_collapsed: bool,
    pub tray_visible_confirmed: bool,
    pub home_location: Option<HomeLocation>,
    /// The user dismissed the "no home location" prompt.
    pub home_banner_ignored: bool,
    /// Raise OS desktop notifications for alerts and events.
    pub system_notifications: bool,
    /// Linux: run the app through XWayland so widget window levels work. Needs a restart.
    pub use_xwayland: bool,
    /// Glide charts continuously between samples instead of stepping per sample.
    pub smooth_chart_scroll: bool,
    /// Windows: relaunch elevated through a UAC prompt at start when not already elevated.
    pub run_elevated: bool,
    /// Linux: reopen the app by itself once an upgrade has replaced it.
    pub restart_after_update: bool,
    /// Show the main window on a sign-in start instead of keeping it in the tray.
    pub show_window_at_sign_in: bool,
    /// IANA zone id (`Europe/Berlin`) every timestamp is shown in; `None` follows the system zone.
    pub time_zone: Option<String>,
    /// 24-hour or 12-hour clock for every displayed time.
    pub time_format: ClockStyle,
    /// Round the corners of the main window where the platform allows it.
    pub rounded_corners: bool,
    /// Corner radius in logical pixels; read it through [`UiConfig::effective_corner_radius`].
    #[serde(deserialize_with = "corner_radius_from_any")]
    pub corner_radius: u8,
    /// Interface scale in percent, one of [`crate::scale::CHOICES`].
    #[serde(deserialize_with = "interface_scale_from_any")]
    pub interface_scale: u16,
    /// Feature-owned UI state such as expanded sections, keyed by dotted names in `config::keys`.
    /// Sites opened by IP lookups, host lookups and web searches.
    pub lookup_providers: LookupProviders,
    pub ui_state: BTreeMap<String, serde_json::Value>,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            theme_id: "glass".to_owned(),
            title_bar: TitleBar::default(),
            click_target: ClickTarget::default(),
            reduced_motion: ReducedMotion::default(),
            renderer: Renderer::default(),
            effects_tier: EffectsTier::default(),
            background_speed: BackgroundSpeed::default(),
            control_fill: ControlFill::default(),
            tray_badge_colours: TrayBadgeColours::default(),
            network_rate_unit: NetworkRateUnit::default(),
            overview_disk: None,
            sidebar_collapsed: false,
            tray_visible_confirmed: false,
            home_location: None,
            home_banner_ignored: false,
            system_notifications: true,
            use_xwayland: false,
            smooth_chart_scroll: true,
            run_elevated: false,
            restart_after_update: true,
            show_window_at_sign_in: false,
            time_zone: None,
            time_format: ClockStyle::default(),
            rounded_corners: false,
            corner_radius: UiConfig::DEFAULT_CORNER_RADIUS,
            interface_scale: crate::scale::DEFAULT_PERCENT,
            lookup_providers: LookupProviders::default(),
            ui_state: BTreeMap::new(),
        }
    }
}

impl UiConfig {
    pub const CORNER_RADIUS_MIN: u8 = 4;
    pub const CORNER_RADIUS_MAX: u8 = 24;
    pub const DEFAULT_CORNER_RADIUS: u8 = 12;

    pub fn clamp_corner_radius(radius: u8) -> u8 {
        radius.clamp(Self::CORNER_RADIUS_MIN, Self::CORNER_RADIUS_MAX)
    }

    pub fn effective_corner_radius(&self) -> u8 {
        Self::clamp_corner_radius(self.corner_radius)
    }
}

/// Accepts any JSON number and clamps it, so a hand-edited radius such as 300 or -1 cannot make the
/// whole file unreadable; a value that is not a number falls back to the default.
fn corner_radius_from_any<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u8, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    let min = f64::from(UiConfig::CORNER_RADIUS_MIN);
    let max = f64::from(UiConfig::CORNER_RADIUS_MAX);
    Ok(value
        .as_f64()
        .map_or(UiConfig::DEFAULT_CORNER_RADIUS, |radius| {
            radius.round().clamp(min, max) as u8
        }))
}

/// Takes the nearest offered scale, so a hand-edited value cannot leave the app unusably small or
/// large; a value that is not a number falls back to the default.
fn interface_scale_from_any<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u16, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value
        .as_f64()
        .map_or(crate::scale::DEFAULT_PERCENT, |percent| {
            AppScale::nearest(percent).percent()
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_interface_scale_loads_as_an_offered_percentage() {
        let scale = |json| {
            serde_json::from_str::<UiConfig>(json)
                .unwrap()
                .interface_scale
        };
        assert_eq!(scale("{}"), 100);
        assert_eq!(scale(r#"{"interface_scale":125}"#), 125);
        assert_eq!(scale(r#"{"interface_scale":1000}"#), 150);
        assert_eq!(scale(r#"{"interface_scale":1.5}"#), 90);
        assert_eq!(scale(r#"{"interface_scale":"big"}"#), 100);
    }

    fn radius_from(json: &str) -> u8 {
        serde_json::from_str::<UiConfig>(json)
            .unwrap()
            .corner_radius
    }

    #[test]
    fn corners_default_to_square_with_a_mid_range_radius() {
        let config = UiConfig::default();
        assert!(!config.rounded_corners);
        assert_eq!(config.corner_radius, 12);
        assert_eq!(config.effective_corner_radius(), 12);
    }

    #[test]
    fn out_of_range_radii_are_clamped_on_load() {
        assert_eq!(radius_from(r#"{"corner_radius":0}"#), 4);
        assert_eq!(radius_from(r#"{"corner_radius":3}"#), 4);
        assert_eq!(radius_from(r#"{"corner_radius":4}"#), 4);
        assert_eq!(radius_from(r#"{"corner_radius":17}"#), 17);
        assert_eq!(radius_from(r#"{"corner_radius":24}"#), 24);
        assert_eq!(radius_from(r#"{"corner_radius":25}"#), 24);
        assert_eq!(radius_from(r#"{"corner_radius":255}"#), 24);
        assert_eq!(radius_from(r#"{"corner_radius":300}"#), 24);
        assert_eq!(radius_from(r#"{"corner_radius":-5}"#), 4);
        assert_eq!(radius_from(r#"{"corner_radius":"big"}"#), 12);
    }

    #[test]
    fn effective_radius_clamps_values_set_in_memory() {
        for (stored, effective) in [(0, 4), (3, 4), (9, 9), (25, 24), (255, 24)] {
            let config = UiConfig {
                corner_radius: stored,
                ..UiConfig::default()
            };
            assert_eq!(
                config.effective_corner_radius(),
                effective,
                "stored {stored}"
            );
        }
    }

    #[test]
    fn older_files_load_with_corner_defaults_and_the_fields_round_trip() {
        let old: UiConfig = serde_json::from_str(r#"{"version":1,"theme_id":"x"}"#).unwrap();
        assert!(!old.rounded_corners);
        assert_eq!(old.corner_radius, 12);
        let rounded = UiConfig {
            rounded_corners: true,
            corner_radius: 20,
            ..UiConfig::default()
        };
        let json = serde_json::to_string(&rounded).unwrap();
        assert_eq!(serde_json::from_str::<UiConfig>(&json).unwrap(), rounded);
    }
}

impl UiConfig {
    /// Reads a file that does not load as a whole one field at a time, so a bad value costs only
    /// its own setting. Also returns the names of the fields left at their defaults.
    pub fn from_readable_fields(
        fields: serde_json::Map<String, serde_json::Value>,
    ) -> (Self, Vec<String>) {
        let mut readable = serde_json::Map::new();
        let mut unreadable = Vec::new();
        for (name, value) in fields {
            let alone = serde_json::Map::from_iter([(name.clone(), value.clone())]);
            if Self::deserialize(serde_json::Value::Object(alone)).is_ok() {
                readable.insert(name, value);
            } else {
                unreadable.push(name);
            }
        }
        let config = Self::deserialize(serde_json::Value::Object(readable)).unwrap_or_default();
        (config, unreadable)
    }

    /// Logs a custom lookup template that no longer validates. It is kept as written so the
    /// user can fix it in Settings; lookups refuse it until then.
    pub fn log_invalid_lookup_templates(&self) {
        for kind in [LookupKind::Ip, LookupKind::Host, LookupKind::Search] {
            if let Err(error) = self.lookup_providers.choice(kind).template(kind) {
                tracing::warn!(?kind, %error, "custom lookup address is not valid");
            }
        }
    }
}

#[cfg(test)]
mod lookup_tests {
    use uplink_core::ProviderChoice;

    use super::*;

    #[test]
    fn lookup_providers_default_and_survive_a_round_trip() {
        let mut config = UiConfig::default();
        assert_eq!(config.lookup_providers, LookupProviders::default());
        config.lookup_providers.search = ProviderChoice::Custom {
            template: "https://s.example/?q={query}".into(),
        };
        let json = serde_json::to_string(&config).unwrap();
        assert_eq!(serde_json::from_str::<UiConfig>(&json).unwrap(), config);
    }

    #[test]
    fn a_file_without_the_field_loads_the_defaults() {
        let old: UiConfig = serde_json::from_str(r#"{"theme_id":"x"}"#).unwrap();
        assert_eq!(old.lookup_providers, LookupProviders::default());
    }

    #[test]
    fn an_invalid_custom_template_survives_load() {
        let json =
            r#"{"lookup_providers":{"ip":{"kind":"custom","template":"http://nope/{query}"}}}"#;
        let config: UiConfig = serde_json::from_str(json).unwrap();
        assert_eq!(
            config.lookup_providers.ip,
            ProviderChoice::Custom {
                template: "http://nope/{query}".into()
            }
        );
        assert!(config.lookup_providers.ip.template(LookupKind::Ip).is_err());
    }
}
