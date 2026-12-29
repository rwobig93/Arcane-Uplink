//! The tray menu as data, shared by both platforms: Windows draws it through the themed popup
//! host, other platforms map the same entries onto native menu items so labels never drift.

use super::bridge::{ids, BridgeEvent};
use super::stats::{format_quick_stats, widgets_toggle_text, ConnState};
use super::Message as TrayMessage;
use crate::kit::context_menu::{ContextMenu, MenuEntry, MenuItem};
use crate::shell::Message;

/// Native menu item id prefix; the rest is the entry index.
pub const ENTRY_PREFIX: &str = "entry:";

const NO_WIDGETS_HINT: &str = "Add a widget on the Widgets page first";
pub const MAKE_INTERACTIVE: &str = "Make widgets interactive";

/// Whether widgets exist and are currently visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WidgetsState {
    None,
    Shown,
    Hidden,
}

/// Everything the menu text depends on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MenuInputs {
    pub conn: ConnState,
    /// Inside a Flatpak.
    pub sandboxed: bool,
    pub collectors_total: usize,
    pub collectors_degraded: usize,
    pub unread: u32,
    pub widgets: WidgetsState,
    /// Some widget ignores the pointer, so the menu offers the way back.
    pub click_through: bool,
}

/// The action of a menu item that the tray handles itself.
pub fn tray_action(id: &'static str) -> Message {
    Message::Tray(TrayMessage::Bridge(BridgeEvent::Menu {
        id: id.to_owned(),
        token: None,
    }))
}

fn events_label(unread: u32) -> String {
    if unread == 0 {
        "Events".to_owned()
    } else {
        format!("Events ({unread} unread)")
    }
}

/// The menu entries in display order. Features that extend the menu push onto the returned
/// vector before it becomes a [`ContextMenu`].
pub fn entries(inputs: &MenuInputs) -> Vec<MenuEntry<Message>> {
    let mut entries = vec![
        MenuEntry::Header(format_quick_stats(
            inputs.conn,
            inputs.sandboxed,
            inputs.collectors_total,
            inputs.collectors_degraded,
        )),
        MenuEntry::Item(MenuItem::new("Open Arcane Uplink", Message::ShowMain)),
        MenuEntry::Item(MenuItem::new("Hide window", Message::HideMain)),
        MenuEntry::Item(MenuItem::new(
            events_label(inputs.unread),
            tray_action(ids::EVENTS),
        )),
    ];
    entries.push(MenuEntry::Item(match inputs.widgets {
        WidgetsState::None => {
            MenuItem::new(widgets_toggle_text(false), tray_action(ids::WIDGETS_TOGGLE))
                .enabled(false)
                .hint(NO_WIDGETS_HINT)
        }
        WidgetsState::Shown => {
            MenuItem::new(widgets_toggle_text(false), tray_action(ids::WIDGETS_TOGGLE))
        }
        WidgetsState::Hidden => {
            MenuItem::new(widgets_toggle_text(true), tray_action(ids::WIDGETS_TOGGLE))
        }
    }));
    // A click-through widget cannot be right-clicked, so its way back lives here.
    if inputs.click_through {
        entries.push(MenuEntry::Item(MenuItem::new(
            MAKE_INTERACTIVE,
            Message::WidgetWindow(crate::widgets::Message::ClearClickThrough),
        )));
    }
    entries.push(MenuEntry::Separator);
    entries.push(MenuEntry::Item(MenuItem::new(
        "Quit",
        tray_action(ids::QUIT),
    )));
    entries
}

pub fn model(inputs: &MenuInputs) -> ContextMenu<Message> {
    let mut menu = ContextMenu::new();
    for entry in entries(inputs) {
        menu.push(entry);
    }
    menu
}

/// One row of the native menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeRow {
    Item {
        id: String,
        label: String,
        enabled: bool,
    },
    Separator,
}

/// Maps the model onto native rows: header lines become disabled items, and item ids carry the
/// entry index so a click resolves back to the model's action.
#[cfg_attr(windows, allow(dead_code))]
pub fn native_rows(entries: &[MenuEntry<Message>]) -> Vec<NativeRow> {
    let mut rows = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        match entry {
            MenuEntry::Item(item) => rows.push(NativeRow::Item {
                id: format!("{ENTRY_PREFIX}{index}"),
                label: item.label.clone(),
                enabled: item.enabled,
            }),
            MenuEntry::Separator => rows.push(NativeRow::Separator),
            MenuEntry::Header(text) => {
                rows.extend(
                    text.lines()
                        .enumerate()
                        .map(|(line, text)| NativeRow::Item {
                            id: format!("header:{index}:{line}"),
                            label: text.to_owned(),
                            enabled: false,
                        }),
                )
            }
        }
    }
    rows
}

/// The action behind a native item id, resolved against the current model.
#[cfg_attr(windows, allow(dead_code))]
pub fn native_action(id: &str, inputs: &MenuInputs) -> Option<Message> {
    let index: usize = id.strip_prefix(ENTRY_PREFIX)?.parse().ok()?;
    match entries(inputs).into_iter().nth(index)? {
        MenuEntry::Item(item) if item.enabled => Some(item.action),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs(unread: u32, widgets: WidgetsState) -> MenuInputs {
        MenuInputs {
            conn: ConnState::Connected,
            sandboxed: false,
            collectors_total: 3,
            collectors_degraded: 1,
            unread,
            widgets,
            click_through: false,
        }
    }

    #[test]
    fn make_widgets_interactive_shows_only_while_a_widget_is_click_through() {
        let plain = entries(&inputs(0, WidgetsState::Shown));
        assert!(!item_labels(&plain)
            .iter()
            .any(|(label, _)| label == MAKE_INTERACTIVE));

        let through = MenuInputs {
            click_through: true,
            ..inputs(0, WidgetsState::Hidden)
        };
        let model = entries(&through);
        let item = model
            .iter()
            .find_map(|e| match e {
                MenuEntry::Item(i) if i.label == MAKE_INTERACTIVE => Some(i),
                _ => None,
            })
            .expect("the way back is offered");
        assert!(item.enabled);
        assert!(matches!(
            item.action,
            Message::WidgetWindow(crate::widgets::Message::ClearClickThrough)
        ));
        let MenuEntry::Item(last) = model.last().unwrap() else {
            panic!("last entry is Quit");
        };
        assert_eq!(last.label, "Quit");
        let index = model
            .iter()
            .position(|e| matches!(e, MenuEntry::Item(i) if i.label == MAKE_INTERACTIVE))
            .unwrap();
        assert!(matches!(
            native_action(&format!("{ENTRY_PREFIX}{index}"), &through),
            Some(Message::WidgetWindow(
                crate::widgets::Message::ClearClickThrough
            ))
        ));
    }

    fn item_labels(entries: &[MenuEntry<Message>]) -> Vec<(String, bool)> {
        entries
            .iter()
            .filter_map(|e| match e {
                MenuEntry::Item(i) => Some((i.label.clone(), i.enabled)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn open_and_hide_say_what_they_act_on() {
        let items = item_labels(&entries(&inputs(0, WidgetsState::Shown)));
        assert_eq!(items[0].0, "Open Arcane Uplink");
        assert_eq!(items[1].0, "Hide window");
    }

    #[test]
    fn the_header_has_two_stats_lines() {
        let entries = entries(&inputs(0, WidgetsState::Shown));
        let MenuEntry::Header(text) = &entries[0] else {
            panic!("first entry is the header");
        };
        assert_eq!(text.lines().count(), 2);
    }

    #[test]
    fn the_events_entry_shows_the_unread_count_only_when_there_is_one() {
        for (unread, expected) in [
            (0, "Events"),
            (5, "Events (5 unread)"),
            (12, "Events (12 unread)"),
        ] {
            let items = item_labels(&entries(&inputs(unread, WidgetsState::Shown)));
            assert_eq!(items[2].0, expected);
        }
    }

    #[test]
    fn the_widgets_entry_follows_the_widget_state() {
        let none = entries(&inputs(0, WidgetsState::None));
        let items = item_labels(&none);
        assert_eq!(items[3], ("Hide widgets".to_owned(), false));
        let MenuEntry::Item(item) = &none[4] else {
            panic!("widgets entry");
        };
        assert_eq!(item.hint.as_deref(), Some(NO_WIDGETS_HINT));

        let shown = item_labels(&entries(&inputs(0, WidgetsState::Shown)));
        assert_eq!(shown[3], ("Hide widgets".to_owned(), true));
        let hidden = item_labels(&entries(&inputs(0, WidgetsState::Hidden)));
        assert_eq!(hidden[3], ("Show widgets".to_owned(), true));
    }

    #[test]
    fn the_menu_ends_with_a_separator_and_quit() {
        let entries = entries(&inputs(0, WidgetsState::Shown));
        assert!(matches!(&entries[entries.len() - 2], MenuEntry::Separator));
        let MenuEntry::Item(last) = entries.last().unwrap() else {
            panic!("last entry is Quit");
        };
        assert_eq!(last.label, "Quit");
    }

    #[test]
    fn native_labels_equal_the_model() {
        for widgets in [
            WidgetsState::None,
            WidgetsState::Shown,
            WidgetsState::Hidden,
        ] {
            let input = inputs(5, widgets);
            let model = entries(&input);
            let mut expected = Vec::new();
            for entry in &model {
                match entry {
                    MenuEntry::Item(i) => expected.push((i.label.clone(), i.enabled)),
                    MenuEntry::Header(h) => {
                        expected.extend(h.lines().map(|l| (l.to_owned(), false)))
                    }
                    MenuEntry::Separator => {}
                }
            }
            let native: Vec<(String, bool)> = native_rows(&model)
                .into_iter()
                .filter_map(|row| match row {
                    NativeRow::Item { label, enabled, .. } => Some((label, enabled)),
                    NativeRow::Separator => None,
                })
                .collect();
            assert_eq!(native, expected);
        }
    }

    #[test]
    fn a_native_id_resolves_to_the_model_action() {
        let input = inputs(0, WidgetsState::Shown);
        assert!(matches!(
            native_action("entry:1", &input),
            Some(Message::ShowMain)
        ));
        assert!(matches!(
            native_action("entry:2", &input),
            Some(Message::HideMain)
        ));
        assert!(native_action("entry:0", &input).is_none());
        assert!(native_action("header:0:0", &input).is_none());
        let disabled = inputs(0, WidgetsState::None);
        assert!(native_action("entry:4", &disabled).is_none());
    }
}
