//! Owner of the OS tray icon. Windows draws the menu itself (see `menu.rs`); other platforms
//! get a native menu mapped from the same model.

use std::time::{Duration, Instant};

#[cfg(not(windows))]
use tray_icon::menu::{Menu, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};
#[cfg(not(windows))]
use uplink_host::hostlog::HostLog;

use super::badge::{badge_label, base_icon, render_badged_icon, BadgeStyle};
use super::bridge::Bridge;
use super::menu::MenuInputs;
use crate::config::TrayBadgeColours;
use crate::theme::Palette;

const TOOLTIP: &str = "Arcane Uplink";

/// Tray tooltip; the count is in the text because the badge on the icon is only a picture.
fn tooltip_text(unread: u32) -> String {
    match (unread, badge_label(unread)) {
        (1, _) => format!("{TOOLTIP} - 1 unread event"),
        (_, Some(label)) => format!("{TOOLTIP} - {label} unread events"),
        (_, None) => TOOLTIP.to_owned(),
    }
}

/// Minimum gap between two logged icon failures.
const FAILURE_LOG_INTERVAL: Duration = Duration::from_secs(60);

/// Lets the first failure through, then at most one per interval with the number suppressed
/// since the last one.
#[derive(Debug, Default)]
struct FailureLimiter {
    last: Option<Instant>,
    suppressed: u32,
}

impl FailureLimiter {
    /// Returns the suppressed count to log with, or `None` while the failure is held back.
    fn admit(&mut self, now: Instant) -> Option<u32> {
        let due = self
            .last
            .is_none_or(|last| now.saturating_duration_since(last) >= FAILURE_LOG_INTERVAL);
        if due {
            self.last = Some(now);
            Some(std::mem::take(&mut self.suppressed))
        } else {
            self.suppressed = self.suppressed.saturating_add(1);
            None
        }
    }
}

/// Edge length of the tray slot when the platform cannot report one.
const FALLBACK_SLOT_SIZE: u32 = 32;

/// Edge length in pixels of the small-icon slot the shell draws the tray icon into, so the
/// bitmap is rendered at its final size instead of being downscaled by the OS.
#[cfg(windows)]
fn slot_size() -> u32 {
    use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
    use windows::Win32::UI::WindowsAndMessaging::SM_CXSMICON;

    // SAFETY: both calls only read system values and have no preconditions.
    let px = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()) };
    u32::try_from(px)
        .ok()
        .filter(|px| (8..=128).contains(px))
        .unwrap_or(FALLBACK_SLOT_SIZE)
}

#[cfg(not(windows))]
fn slot_size() -> u32 {
    FALLBACK_SLOT_SIZE
}

/// What the icon currently shows, to skip redundant re-renders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rendered {
    unread: u32,
    style: BadgeStyle,
    size: u32,
}

impl Rendered {
    fn current(unread: u32, palette: &Palette, colours: TrayBadgeColours) -> Self {
        Self {
            unread,
            style: BadgeStyle::for_setting(colours, palette),
            size: slot_size(),
        }
    }
}

pub struct TrayHandle {
    icon: TrayIcon,
    rendered: Rendered,
    /// Inputs of the native menu last installed; `None` until the first sync.
    #[cfg_attr(windows, allow(dead_code))]
    menu: Option<MenuInputs>,
    failures: FailureLimiter,
}

impl TrayHandle {
    /// Must run once the event loop is pumping messages (Windows needs its message window to
    /// live on a thread with a pump).
    pub fn create(
        unread: u32,
        palette: &Palette,
        colours: TrayBadgeColours,
    ) -> Result<Self, String> {
        Bridge::install_handlers();

        let rendered = Rendered::current(unread, palette, colours);
        let builder = TrayIconBuilder::new()
            .with_id("main-tray")
            .with_tooltip(TOOLTIP)
            .with_icon(Self::icon_for(unread, rendered.style, rendered.size)?);
        // Windows has no native menu: right clicks arrive as click events and open the themed
        // popup. Other platforms keep their native menu, installed by `set_menu`.
        #[cfg(windows)]
        let builder = builder.with_menu_on_right_click(false);
        #[cfg(not(windows))]
        let builder = builder.with_menu_on_left_click(false);
        let icon = builder.build().map_err(|e| e.to_string())?;
        Ok(Self {
            icon,
            rendered,
            menu: None,
            failures: FailureLimiter::default(),
        })
    }

    /// Re-renders the icon and tooltip when the count, badge colours or the slot size (a DPI
    /// change) changed.
    pub fn render(
        &mut self,
        unread: u32,
        palette: &Palette,
        colours: TrayBadgeColours,
    ) -> Result<(), String> {
        let next = Rendered::current(unread, palette, colours);
        if next == self.rendered {
            return Ok(());
        }
        self.icon
            .set_icon(Some(Self::icon_for(unread, next.style, next.size)?))
            .map_err(|e| e.to_string())?;
        self.icon
            .set_tooltip(Some(tooltip_text(unread)))
            .map_err(|e| e.to_string())?;
        self.rendered = next;
        Ok(())
    }

    /// Counts a failed update; returns the number of earlier failures held back when this one
    /// should be logged.
    pub fn note_failure(&mut self, now: Instant) -> Option<u32> {
        self.failures.admit(now)
    }

    /// Replaces the native menu when its inputs changed.
    #[cfg(not(windows))]
    pub fn set_menu(&mut self, inputs: MenuInputs) {
        use super::menu::{entries, native_rows, NativeRow};

        if self.menu == Some(inputs) {
            return;
        }
        let menu = Menu::new();
        for row in native_rows(&entries(&inputs)) {
            let appended = match row {
                NativeRow::Item { id, label, enabled } => {
                    menu.append(&MenuItem::with_id(id, label, enabled, None))
                }
                NativeRow::Separator => menu.append(&PredefinedMenuItem::separator()),
            };
            if let Err(err) = appended {
                HostLog::record(format_args!("tray: menu item failed ({err})"));
            }
        }
        self.icon.set_menu(Some(Box::new(menu)));
        self.menu = Some(inputs);
    }

    fn icon_for(unread: u32, style: BadgeStyle, size: u32) -> Result<Icon, String> {
        let base = base_icon(size);
        let img = match badge_label(unread) {
            Some(label) => render_badged_icon(&base, label, &style),
            None => base,
        };
        Icon::from_rgba(img.pixels, img.size, img.size).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_names_the_unread_count() {
        assert_eq!(tooltip_text(0), "Arcane Uplink");
        assert_eq!(tooltip_text(1), "Arcane Uplink - 1 unread event");
        assert_eq!(tooltip_text(4), "Arcane Uplink - 4 unread events");
        assert_eq!(tooltip_text(40), "Arcane Uplink - 9+ unread events");
    }

    #[test]
    fn failure_log_is_limited_to_one_per_interval_with_a_count() {
        let mut limiter = FailureLimiter::default();
        let t0 = Instant::now();
        assert_eq!(limiter.admit(t0), Some(0));
        assert_eq!(limiter.admit(t0 + Duration::from_secs(1)), None);
        assert_eq!(limiter.admit(t0 + Duration::from_secs(30)), None);
        assert_eq!(limiter.admit(t0 + FAILURE_LOG_INTERVAL), Some(2));
        assert_eq!(limiter.admit(t0 + FAILURE_LOG_INTERVAL), None);
    }
}
