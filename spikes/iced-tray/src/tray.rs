//! Tray icon owner: builds the menu and swaps the icon when the unread count changes.

use tray_icon::menu::{Menu, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::badge;
use crate::bridge::{ids, Bridge};

/// Icon size handed to the OS; hosts downscale to the DPI-specific size.
const TRAY_ICON_SIZE: u32 = 32;

pub struct Tray {
    icon: TrayIcon,
}

impl Tray {
    /// Must run on the thread that owns the event loop (Windows needs its message pump).
    pub fn create(count: u32) -> Result<Self, String> {
        Bridge::install_tray_handlers();

        let menu = Menu::new();
        let item = |id: &str, text: &str| MenuItem::with_id(id, text, true, None);
        menu.append_items(&[
            &item(ids::SHOW, "Show"),
            &item(ids::HIDE, "Hide"),
            &PredefinedMenuItem::separator(),
            &item(ids::WIDGETS, "Widgets"),
            &item(ids::QUICK_STATS, "Quick stats"),
            &PredefinedMenuItem::separator(),
            &item(ids::COUNT_UP, "Unread +1"),
            &item(ids::COUNT_RESET, "Unread reset"),
            &item(ids::TEST_TOAST, "Test toast"),
            &item(ids::CLOSE_WINDOW, "Close window"),
            &PredefinedMenuItem::separator(),
            &item(ids::QUIT, "Quit"),
        ])
        .map_err(|e| e.to_string())?;

        let icon = TrayIconBuilder::new()
            .with_id("spike")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip("iced tray spike")
            .with_icon(Self::icon_for(count)?)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { icon })
    }

    pub fn set_count(&self, count: u32) -> Result<(), String> {
        self.icon
            .set_icon(Some(Self::icon_for(count)?))
            .map_err(|e| e.to_string())?;
        let tip = match badge::badge_label(count) {
            Some(label) => format!("iced tray spike ({label} unread)"),
            None => "iced tray spike".to_owned(),
        };
        self.icon.set_tooltip(Some(tip)).map_err(|e| e.to_string())
    }

    fn icon_for(count: u32) -> Result<Icon, String> {
        let img = badge::render(count, TRAY_ICON_SIZE);
        Icon::from_rgba(img.pixels, img.size, img.size).map_err(|e| e.to_string())
    }
}
