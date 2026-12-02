//! Owner of the OS tray icon and its menu items.

use tray_icon::menu::{Menu, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use super::badge::{badge_fill, badge_label, badge_ring, base_icon, render_badged_icon};
use super::bridge::{ids, Bridge};
use super::stats::{format_quick_stats, widgets_toggle_text, ConnState};
use crate::theme::Palette;

const TOOLTIP: &str = "Arcane Uplink";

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
    fill: [u8; 3],
    ring: [u8; 3],
    size: u32,
}

impl Rendered {
    fn current(unread: u32, palette: &Palette) -> Self {
        Self {
            unread,
            fill: badge_fill(palette),
            ring: badge_ring(palette),
            size: slot_size(),
        }
    }
}

pub struct TrayHandle {
    icon: TrayIcon,
    quick_stats: MenuItem,
    widgets: MenuItem,
    rendered: Rendered,
    stats_text: String,
}

impl TrayHandle {
    /// Must run once the event loop is pumping messages (Windows needs its message window to
    /// live on a thread with a pump).
    pub fn create(unread: u32, palette: &Palette) -> Result<Self, String> {
        Bridge::install_handlers();

        let rendered = Rendered::current(unread, palette);
        let stats_text = format_quick_stats(ConnState::Connecting, 0, 0);
        let quick_stats = MenuItem::with_id(ids::QUICK_STATS, &stats_text, false, None);
        let widgets =
            MenuItem::with_id(ids::WIDGETS_TOGGLE, widgets_toggle_text(false), true, None);
        let show = MenuItem::with_id(ids::SHOW, "Show", true, None);
        let hide = MenuItem::with_id(ids::HIDE, "Hide", true, None);
        let quit = MenuItem::with_id(ids::QUIT, "Quit", true, None);
        let menu = Menu::new();
        menu.append_items(&[
            &quick_stats,
            &PredefinedMenuItem::separator(),
            &show,
            &hide,
            &widgets,
            &PredefinedMenuItem::separator(),
            &quit,
        ])
        .map_err(|e| e.to_string())?;

        let icon = TrayIconBuilder::new()
            .with_id("main-tray")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip(TOOLTIP)
            .with_icon(Self::icon_for(unread, palette, rendered.size)?)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            icon,
            quick_stats,
            widgets,
            rendered,
            stats_text,
        })
    }

    /// Re-renders the icon and tooltip when the count, badge colours or the slot size (a DPI
    /// change) changed.
    pub fn render(&mut self, unread: u32, palette: &Palette) -> Result<(), String> {
        let next = Rendered::current(unread, palette);
        if next == self.rendered {
            return Ok(());
        }
        self.icon
            .set_icon(Some(Self::icon_for(unread, palette, next.size)?))
            .map_err(|e| e.to_string())?;
        let tooltip = match badge_label(unread) {
            Some(label) => format!("{TOOLTIP} ({label} unread)"),
            None => TOOLTIP.to_owned(),
        };
        self.icon
            .set_tooltip(Some(tooltip))
            .map_err(|e| e.to_string())?;
        self.rendered = next;
        Ok(())
    }

    pub fn set_stats_text(&mut self, text: String) {
        if text != self.stats_text {
            self.quick_stats.set_text(&text);
            self.stats_text = text;
        }
    }

    pub fn set_widgets_hidden(&self, hidden: bool) {
        self.widgets.set_text(widgets_toggle_text(hidden));
    }

    fn icon_for(unread: u32, palette: &Palette, size: u32) -> Result<Icon, String> {
        let base = base_icon(size);
        let img = match badge_label(unread) {
            Some(label) => render_badged_icon(&base, label, palette),
            None => base,
        };
        Icon::from_rgba(img.pixels, img.size, img.size).map_err(|e| e.to_string())
    }
}
