//! A widget's right-click menu and the one-time click-through confirmation, built as data so
//! each kind's entries can be checked without a window.
//!
//! Item actions are shell messages: widget actions go back to the widget runtime, while
//! [`MenuRequest`]s ask the shell for another popup or the main window.

use iced::Point;
use uplink_host::widgets::manager::ModeInfo;
use uplink_host::widgets::{WidgetMode, WidgetView};

use super::kind::WidgetKind;
use super::{MenuRequest, Message as WidgetMessage};
use crate::copy::widget_mode_label;
use crate::kit::context_menu::{ContextMenu, MenuItem};
use crate::shell::popup::PopupMessage;
use crate::shell::Message;

pub const REFRESH: &str = "Refresh now";
pub const CLICK_THROUGH: &str = "Click-through";
pub const SMOOTH_ANIMATIONS: &str = "Smooth animations";
pub const SETTINGS: &str = "Widget settings...";
pub const CLOSE: &str = "Close widget";
const MODE_HEADER: &str = "Mode";
const FIT_WIDTH: &str = "Fit to screen width";
const RESTORE_WIDTH: &str = "Restore width";
const MODE_UNAVAILABLE: &str = "Not available on this desktop";
const UNDO_WITH_TRAY: &str = "Undo from the tray menu or Widgets page";
const UNDO_WITHOUT_TRAY: &str = "Undo from the Widgets page";
pub const CONFIRM: &str = "Turn on click-through";
const CANCEL: &str = "Cancel";
/// Wide enough for the confirmation's longest header line.
const CONFIRM_WIDTH: f32 = 280.0;

fn widget(message: WidgetMessage) -> Message {
    Message::WidgetWindow(message)
}

/// Where click-through is undone, depending on whether a tray icon exists.
fn undo_hint(tray: bool) -> &'static str {
    if tray {
        UNDO_WITH_TRAY
    } else {
        UNDO_WITHOUT_TRAY
    }
}

/// Everything one widget's menu depends on.
#[derive(Debug, Clone, Copy)]
pub struct WidgetMenu<'a> {
    pub view: &'a WidgetView,
    pub modes: &'a [ModeInfo],
    /// A full strip currently stretched to the display width.
    pub expanded: bool,
    /// The session lets a window be positioned, so fitting to the screen width is offered.
    pub can_fit_width: bool,
    /// Click-through was already confirmed this session, so turning it on asks nothing.
    pub confirmed: bool,
    /// A tray icon exists to undo click-through from.
    pub tray: bool,
    /// The right press, in the widget window's coordinates.
    pub local: Point,
}

impl WidgetMenu<'_> {
    pub fn build(&self) -> ContextMenu<Message> {
        let id = &self.view.id;
        let kind = WidgetKind::from_id(&self.view.kind);
        let mut menu = ContextMenu::new();
        if kind.is_none_or(WidgetKind::offers_refresh) {
            menu = menu
                .item(MenuItem::new(
                    REFRESH,
                    widget(WidgetMessage::Refresh(id.clone())),
                ))
                .separator();
        }
        menu = menu.header(MODE_HEADER);
        for mode in WidgetMode::ALL {
            let available = self
                .modes
                .iter()
                .find(|info| info.mode == mode)
                .is_none_or(|info| info.available);
            let mut item = MenuItem::new(
                widget_mode_label(mode),
                widget(WidgetMessage::SetMode(id.clone(), mode)),
            )
            .checked(self.view.mode == mode)
            .enabled(available);
            if !available {
                item = item.hint(MODE_UNAVAILABLE);
            }
            menu = menu.item(item);
        }
        menu = menu.separator();
        if self.can_fit_width
            && self.view.effective_mode != Some(WidgetMode::Dock)
            && kind.is_some_and(WidgetKind::expands_to_display_width)
        {
            let label = if self.expanded {
                RESTORE_WIDTH
            } else {
                FIT_WIDTH
            };
            menu = menu.item(MenuItem::new(
                label,
                widget(WidgetMessage::ToggleExpand(id.clone())),
            ));
        }
        menu.item(
            MenuItem::new(
                SMOOTH_ANIMATIONS,
                widget(WidgetMessage::SetSmoothAnimations {
                    id: id.clone(),
                    enabled: !self.view.smooth_animations,
                }),
            )
            .checked(self.view.smooth_animations),
        )
        .item(
            MenuItem::new(CLICK_THROUGH, self.click_through_action())
                .checked(self.view.click_through)
                .hint(undo_hint(self.tray)),
        )
        .item(MenuItem::new(
            SETTINGS,
            widget(WidgetMessage::Menu(MenuRequest::OpenSettings)),
        ))
        .separator()
        .item(MenuItem::new(
            CLOSE,
            widget(WidgetMessage::Close(id.clone())),
        ))
    }

    fn click_through_action(&self) -> Message {
        let id = self.view.id.clone();
        if self.view.click_through || self.confirmed {
            return widget(WidgetMessage::SetClickThrough {
                id,
                enabled: !self.view.click_through,
            });
        }
        widget(WidgetMessage::Menu(MenuRequest::ConfirmClickThrough {
            id,
            local: self.local,
        }))
    }
}

/// The question asked before click-through is first turned on in a session: the widget stops
/// taking right-clicks, so the way back has to be known before the menu disappears.
pub fn confirm_click_through(id: &str, tray: bool) -> ContextMenu<Message> {
    let undo = if tray {
        "widget. Undo from the tray menu or\nthe Widgets page."
    } else {
        "widget. Undo from the Widgets page."
    };
    ContextMenu::new()
        .width(CONFIRM_WIDTH)
        .header(format!(
            "Turn on click-through?\nRight-click will stop working on this\n{undo}"
        ))
        .item(MenuItem::new(
            CONFIRM,
            widget(WidgetMessage::SetClickThrough {
                id: id.to_owned(),
                enabled: true,
            }),
        ))
        .item(MenuItem::new(CANCEL, Message::Popup(PopupMessage::Dismiss)))
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use uplink_host::widgets::config::WidgetGeometry;

    use super::*;
    use crate::kit::context_menu::MenuEntry;

    fn view(kind: &str, mode: WidgetMode, click_through: bool) -> WidgetView {
        WidgetView {
            id: "w1".into(),
            kind: kind.into(),
            mode,
            effective_mode: Some(mode),
            mode_note: None,
            open: true,
            geometry: WidgetGeometry::sized(300.0, 120.0, None),
            settings: Value::Null,
            click_through,
            monitor: None,
            smooth_animations: true,
            name: None,
        }
    }

    fn modes(desktop: bool) -> Vec<ModeInfo> {
        WidgetMode::ALL
            .into_iter()
            .map(|mode| ModeInfo {
                mode,
                available: mode != WidgetMode::OnDesktop || desktop,
                reason: None,
                note: None,
            })
            .collect()
    }

    fn menu_for(view: &WidgetView, modes: &[ModeInfo], confirmed: bool) -> ContextMenu<Message> {
        WidgetMenu {
            view,
            modes,
            expanded: false,
            can_fit_width: true,
            confirmed,
            tray: true,
            local: Point::new(12.0, 8.0),
        }
        .build()
    }

    fn item<'a>(menu: &'a ContextMenu<Message>, label: &str) -> Option<&'a MenuItem<Message>> {
        menu.entries().iter().find_map(|entry| match entry {
            MenuEntry::Item(item) if item.label == label => Some(item),
            _ => None,
        })
    }

    #[test]
    fn every_kind_gets_the_common_actions_and_only_the_full_strip_fits_the_screen() {
        let modes = modes(true);
        for kind in WidgetKind::ALL {
            let view = view(kind.id(), WidgetMode::Window, false);
            let menu = menu_for(&view, &modes, false);
            assert_eq!(
                item(&menu, REFRESH).is_some(),
                kind != WidgetKind::NetworkMap,
                "{kind:?}"
            );
            for label in [CLICK_THROUGH, SETTINGS, CLOSE] {
                assert!(item(&menu, label).is_some(), "{kind:?} lacks {label}");
            }
            assert_eq!(
                item(&menu, FIT_WIDTH).is_some(),
                kind.expands_to_display_width(),
                "{kind:?}"
            );
            let MenuEntry::Item(last) = menu.entries().last().unwrap() else {
                panic!("the menu ends with an item");
            };
            assert_eq!(last.label, CLOSE);
        }
    }

    #[test]
    fn smooth_animations_is_a_checked_item_that_flips_the_setting() {
        let modes = modes(true);
        let mut view = view("full", WidgetMode::Window, false);
        let menu = menu_for(&view, &modes, false);
        let entry = item(&menu, SMOOTH_ANIMATIONS).unwrap();
        assert_eq!(entry.checked, Some(true));
        assert!(matches!(
            entry.action,
            Message::WidgetWindow(WidgetMessage::SetSmoothAnimations { enabled: false, .. })
        ));
        view.smooth_animations = false;
        let menu = menu_for(&view, &modes, false);
        let entry = item(&menu, SMOOTH_ANIMATIONS).unwrap();
        assert_eq!(entry.checked, Some(false));
        assert!(matches!(
            entry.action,
            Message::WidgetWindow(WidgetMessage::SetSmoothAnimations { enabled: true, .. })
        ));
    }

    #[test]
    fn fitting_to_the_screen_width_is_hidden_where_windows_cannot_be_positioned() {
        let view = view("full", WidgetMode::Window, false);
        let modes = modes(true);
        let menu = WidgetMenu {
            view: &view,
            modes: &modes,
            expanded: false,
            can_fit_width: false,
            confirmed: false,
            tray: true,
            local: Point::new(12.0, 8.0),
        }
        .build();
        assert!(item(&menu, FIT_WIDTH).is_none());
        assert!(item(&menu, CLOSE).is_some());
    }

    #[test]
    fn a_docked_strip_offers_the_dock_mode_but_not_fitting_to_width() {
        let view = view("full", WidgetMode::Dock, false);
        let modes = modes(true);
        let menu = menu_for(&view, &modes, false);
        let dock = item(&menu, widget_mode_label(WidgetMode::Dock)).unwrap();
        assert_eq!(dock.checked, Some(true));
        assert!(item(&menu, FIT_WIDTH).is_none());
    }

    #[test]
    fn the_current_mode_is_checked_and_unavailable_modes_are_disabled() {
        let view = view("gauges", WidgetMode::AlwaysOnTop, false);
        let modes = modes(false);
        let menu = menu_for(&view, &modes, false);
        let on_top = item(&menu, widget_mode_label(WidgetMode::AlwaysOnTop)).unwrap();
        assert_eq!(on_top.checked, Some(true));
        let window = item(&menu, widget_mode_label(WidgetMode::Window)).unwrap();
        assert_eq!(window.checked, Some(false));
        let desktop = item(&menu, widget_mode_label(WidgetMode::OnDesktop)).unwrap();
        assert!(!desktop.enabled);
        assert_eq!(desktop.hint.as_deref(), Some(MODE_UNAVAILABLE));
    }

    #[test]
    fn click_through_asks_first_once_per_session_and_names_the_way_back() {
        let view = view("full", WidgetMode::Window, false);
        let modes = modes(true);
        let first = menu_for(&view, &modes, false);
        let entry = item(&first, CLICK_THROUGH).unwrap();
        assert_eq!(entry.checked, Some(false));
        assert_eq!(entry.hint.as_deref(), Some(UNDO_WITH_TRAY));
        assert!(matches!(
            &entry.action,
            Message::WidgetWindow(WidgetMessage::Menu(MenuRequest::ConfirmClickThrough { local, .. }))
                if *local == Point::new(12.0, 8.0)
        ));

        let later = menu_for(&view, &modes, true);
        assert!(matches!(
            &item(&later, CLICK_THROUGH).unwrap().action,
            Message::WidgetWindow(WidgetMessage::SetClickThrough { enabled: true, .. })
        ));
    }

    #[test]
    fn the_confirmation_turns_click_through_on_or_dismisses() {
        let menu = confirm_click_through("w1", true);
        let MenuEntry::Header(header) = &menu.entries()[0] else {
            panic!("the question comes first");
        };
        assert!(header.contains("tray menu"));
        assert!(matches!(
            &item(&menu, CONFIRM).unwrap().action,
            Message::WidgetWindow(WidgetMessage::SetClickThrough { id, enabled: true }) if id == "w1"
        ));
        assert!(matches!(
            item(&menu, CANCEL).unwrap().action,
            Message::Popup(PopupMessage::Dismiss)
        ));
        let without_tray = confirm_click_through("w1", false);
        let MenuEntry::Header(header) = &without_tray.entries()[0] else {
            panic!("the question comes first");
        };
        assert!(!header.contains("tray"));
    }
}
