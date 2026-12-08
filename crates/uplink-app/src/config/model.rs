use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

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
    /// IANA zone id (`Europe/Berlin`) every timestamp is shown in; `None` follows the system zone.
    pub time_zone: Option<String>,
    /// Feature-owned UI state such as expanded sections, keyed by dotted names in `config::keys`.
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
            time_zone: None,
            ui_state: BTreeMap::new(),
        }
    }
}
