//! The right-click menu of an event row, in the Log and in the Timeline list.

use uplink_proto::events::EventRecord;

use super::detail::ExclusionTarget;
use super::lib::{is_unread, GoToTarget};
use super::{fields, Message};
use crate::features::FeatureMessage;
use crate::kit::context_menu::{ContextMenu, MenuEntry, MenuItem};
use crate::kit::icon::Icon;
use crate::shell::app::Message as ShellMessage;

/// What a row's menu offers; each item is left out when it does not apply to the event.
pub struct EventMenu;

impl EventMenu {
    /// The menu for `record`, with its actions delivered to the Events screen.
    pub fn build(record: &EventRecord) -> ContextMenu<ShellMessage> {
        let mut menu = ContextMenu::new().header(record.title.clone());
        for entry in Self::items(record) {
            menu.push(entry);
        }
        menu.fit_width()
            .map(|message| ShellMessage::Feature(Box::new(FeatureMessage::Events(message))))
    }

    /// The entries in order: open, read state, navigation, exclusion, copy, file manager.
    pub fn items(record: &EventRecord) -> Vec<MenuEntry<Message>> {
        let item = |label: &str, message: Message| MenuItem::new(label, message);
        let mut entries = vec![MenuEntry::Item(
            item("Open details", Message::Open(record.id)).icon(Icon::Info),
        )];
        if record.criticality.tracks_read_state() {
            let label = if is_unread(record) {
                "Mark as read"
            } else {
                "Mark as unread"
            };
            entries.push(MenuEntry::Item(item(label, Message::ToggleRead(record.id))));
        }
        let mut place = Vec::new();
        if let Some(target) = GoToTarget::for_record(record) {
            place.push(MenuEntry::Item(item(
                &target.label(),
                Message::GoTo(target),
            )));
        }
        if let Some(target) = ExclusionTarget::from_record(record) {
            place.push(MenuEntry::Item(item(
                &target.button_label(),
                Message::ExcludeTarget(target),
            )));
        }
        let mut copy = vec![
            MenuEntry::Item(
                item("Copy summary", Message::CopyText(record.summary.clone())).icon(Icon::Copy),
            ),
            MenuEntry::Item(
                item("Copy all", Message::CopyText(fields::copy_all(record))).icon(Icon::Copy),
            ),
        ];
        if let Some(path) = &record.path {
            copy.push(MenuEntry::Item(
                item("Show in file manager", Message::RevealPath(path.clone()))
                    .icon(Icon::FileText),
            ));
        }
        for group in [place, copy] {
            if group.is_empty() {
                continue;
            }
            entries.push(MenuEntry::Separator);
            entries.extend(group);
        }
        entries
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::events::{field, Criticality, EventField, EventKind, SourceRef};

    use super::*;

    fn record(kind: EventKind, criticality: Criticality) -> EventRecord {
        EventRecord {
            id: 4,
            ts_unix_ms: 1_700_000_000_000,
            kind,
            criticality,
            title: "Title".into(),
            summary: "Summary".into(),
            details: None,
            source_ref: None,
            dedup_key: None,
            read: false,
            fields: Vec::new(),
            path: None,
        }
    }

    fn labels(record: &EventRecord) -> Vec<String> {
        EventMenu::items(record)
            .into_iter()
            .filter_map(|entry| match entry {
                MenuEntry::Item(item) => Some(item.label),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_throughput_row_offers_to_exclude_its_app_and_open_its_history() {
        let mut row = record(EventKind::NetworkThroughput, Criticality::Event);
        row.fields = vec![
            EventField::new(field::APP_ID, "a1"),
            EventField::new(field::APP_NAME, "Curl"),
        ];
        let labels = labels(&row);
        assert_eq!(
            labels,
            [
                "Open details",
                "Mark as read",
                "Go to Network history",
                "Exclude app Curl",
                "Copy summary",
                "Copy all",
            ]
        );
    }

    #[test]
    fn an_install_row_goes_to_the_software_timeline_and_excludes_the_package() {
        let mut row = record(EventKind::InstallAdded, Criticality::Event);
        row.read = true;
        row.source_ref = Some(SourceRef::InstallPackage { key: "k".into() });
        row.fields = vec![EventField::new(field::PACKAGE_NAME, "Foo")];
        let labels = labels(&row);
        assert!(labels.contains(&"Mark as unread".to_owned()));
        assert!(labels.contains(&"Go to Software timeline".to_owned()));
        assert!(labels.contains(&"Exclude package Foo".to_owned()));
    }

    #[test]
    fn a_log_row_has_no_read_toggle_and_a_path_adds_exclusion_and_file_manager() {
        let mut row = record(EventKind::SystemFileChanged, Criticality::Log);
        row.path = Some("/etc/hosts".into());
        let labels = labels(&row);
        assert_eq!(
            labels,
            [
                "Open details",
                "Exclude path hosts",
                "Copy summary",
                "Copy all",
                "Show in file manager"
            ]
        );
    }

    #[test]
    fn a_system_file_row_without_a_path_cannot_be_excluded() {
        let row = record(EventKind::SystemFileChanged, Criticality::Log);
        assert_eq!(labels(&row), ["Open details", "Copy summary", "Copy all"]);
    }

    #[test]
    fn an_unknown_kind_can_be_excluded_by_its_source() {
        let row = record(EventKind::Other("future".into()), Criticality::Log);
        assert_eq!(
            labels(&row),
            [
                "Open details",
                "Exclude source future",
                "Copy summary",
                "Copy all"
            ]
        );
    }

    #[test]
    fn items_send_the_matching_messages() {
        let row = record(EventKind::InstallAdded, Criticality::Event);
        let entries = EventMenu::items(&row);
        let MenuEntry::Item(open) = &entries[0] else {
            panic!("first entry is not an item");
        };
        assert!(matches!(open.action, Message::Open(4)));
        let MenuEntry::Item(toggle) = &entries[1] else {
            panic!("second entry is not an item");
        };
        assert!(matches!(toggle.action, Message::ToggleRead(4)));
        let menu = EventMenu::build(&row);
        assert!(!menu.is_empty());
    }
}
