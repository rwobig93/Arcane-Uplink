//! Rendering for the event types tab.

use iced::widget::{column, container, row, space, text, text_input};
use iced::{Alignment, Element, Length};
use uplink_proto::events::{
    Criticality, EntityExclusion, EventKind, ExclusionPattern, ExclusionSubject,
    NetworkFirstSeenOptions, ThroughputDirection, WatchList, DEFAULT_COMBINED_THROUGHPUT_MBPS,
    DEFAULT_THROUGHPUT_MBPS, MAX_THROUGHPUT_MBPS, MIN_THROUGHPUT_MBPS,
};

use super::super::view::criticality_tone as tone;
use super::model::{
    curated_paths, direction_label, kind_description, kind_has_options, list_label, Row, TypeGroup,
    DIRECTIONS,
};
use super::{direction_slot, slot, Browse, Load, Message, Save, TypesState};
use crate::config::UiConfig;
use crate::copy::{self, event_kind_label, CriticalityLabels, ExclusionCopy};
use crate::kit::badge::Badge;
use crate::kit::collapsible::Collapsible;
use crate::kit::empty_state::EmptyState;
use crate::kit::exclusion_list::{ExclusionItem, ExclusionList as ExclusionListView, PatternField};
use crate::kit::form::small_button;
use crate::kit::panel::{Panel, Section};
use crate::kit::scroll::ScrollPage;
use crate::kit::search_field::{self, SearchField};
use crate::kit::toggle::toggle;
use crate::kit::tooltip::Tooltip;
use crate::theme::{ButtonKind, Palette};

const PATH_PLACEHOLDER: &str = if cfg!(windows) {
    "Full path, for example C:\\Users\\..."
} else {
    "Full path, for example /home/..."
};

/// Width of the criticality pills so their column lines up.
const BADGE_WIDTH: f32 = 72.0;

pub fn tab<'a>(state: &'a TypesState, p: Palette, config: &UiConfig) -> Element<'a, Message> {
    if matches!(state.load, Load::Idle | Load::Loading) {
        return EmptyState::new("Loading event types...").view(p);
    }
    let mut body = column![toolbar(state, config, p), levels_panel(p)].spacing(12);
    if let Load::ReadOnly(reason) = &state.load {
        body = body.push(
            Panel::new(
                text(format!(
                    "Settings cannot be changed right now. {reason} The defaults are shown."
                ))
                .size(13)
                .color(p.warning),
            )
            .view(p),
        );
    }
    let sections = group_sections(state, config, p);
    if sections.is_empty() {
        body = body.push(
            EmptyState::new("No event types match")
                .action_button(
                    "Clear search",
                    ButtonKind::Ghost,
                    Message::Search(String::new()),
                )
                .view(p),
        );
    }
    for section in sections {
        body = body.push(section);
    }
    ScrollPage::new(body).view(p)
}

/// One bordered section per kind group, in display order, showing the rows the search matches.
/// A group whose own name matches shows all of its rows.
fn group_sections<'a>(
    state: &'a TypesState,
    config: &UiConfig,
    p: Palette,
) -> Vec<Element<'a, Message>> {
    let editable = state.editable();
    let rows = state.draft.rows();
    let query = state.search.as_str();
    TypeGroup::ALL
        .into_iter()
        .filter_map(|group| {
            let whole_group = search_field::matches(query, group.label());
            let visible: Vec<&Row> = rows
                .iter()
                .filter(|row| row.group == group && (whole_group || row.matches(query)))
                .collect();
            if visible.is_empty() {
                return None;
            }
            let visible_count = visible.len();
            let mut content = column![].spacing(6);
            for row in visible {
                let header = kind_row(row, editable, p);
                content = content.push(match options_body(state, &row.kind, editable, p) {
                    Some(body) => {
                        let key = TypeGroup::option_key(&row.kind);
                        let open = config.ui_state_bool(&key, TypeGroup::option_default_open(&key));
                        Collapsible::new(key, open, header, body).view(p, Message::Section)
                    }
                    None => header,
                });
            }
            let count = text(format!("{visible_count} types"))
                .size(12)
                .color(p.text_muted);
            let header = row![text(group.label()).size(14).color(p.text_secondary), count]
                .spacing(8)
                .align_y(Alignment::Center);
            // A search shows its matches regardless of the saved state, which stays untouched.
            let open = !query.is_empty()
                || config.ui_state_bool(group.section_key(), group.section_default_open());
            Some(
                Collapsible::new(group.section_key(), open, header, content)
                    .view(p, Message::Section),
            )
        })
        .collect()
}

/// The configuration shown under a kind's header, for kinds that have any.
fn options_body<'a>(
    state: &'a TypesState,
    kind: &EventKind,
    editable: bool,
    p: Palette,
) -> Option<Element<'a, Message>> {
    if !kind_has_options(kind) {
        return None;
    }
    Some(match kind {
        EventKind::SystemFileChanged => system_files(state, editable, p),
        _ => {
            let mut body = column![].spacing(14);
            if *kind == EventKind::NetworkThroughput {
                body = body.push(throughput_threshold(state, editable, p));
            }
            if NetworkFirstSeenOptions::applies_to(kind) {
                body = body.push(ignore_system(state, kind, editable, p));
            }
            if let Some(block) = exclusions_block(state, kind, editable, p) {
                body = body.push(block);
            }
            body.into()
        }
    })
}

/// Which processes count as system processes on this OS.
const SYSTEM_PROCESSES: &str = if cfg!(windows) {
    "System processes are those running as SYSTEM, Local Service, Network Service or a \
     service account; when the account cannot be read, programs in the Windows folder count."
} else {
    "System processes are those running as root or another system account (user ID below \
     1000), and kernel threads."
};

fn ignore_system<'a>(
    state: &'a TypesState,
    kind: &EventKind,
    editable: bool,
    p: Palette,
) -> Element<'a, Message> {
    let subject = if *kind == EventKind::NetworkServiceFirstSeen {
        "service"
    } else {
        "app"
    };
    let toggle_kind = kind.clone();
    let switch = toggle(p, state.draft.ignores_system(kind))
        .size(18)
        .on_toggle_maybe(
            editable.then_some(move |on| Message::IgnoreSystem(toggle_kind.clone(), on)),
        );
    column![
        row![
            switch,
            text("Ignore system processes").size(13).color(p.text),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
        text(format!(
            "When on, the first connection of a {subject} that is a system process is not \
             recorded. {SYSTEM_PROCESSES}"
        ))
        .size(12)
        .color(p.text_secondary),
    ]
    .spacing(6)
    .into()
}

fn levels_panel(p: Palette) -> Element<'static, Message> {
    let mut legend = column![].spacing(6);
    for level in CriticalityLabels::ALL {
        legend = legend.push(
            row![
                level_badge(level, p),
                text(CriticalityLabels::help(level))
                    .size(13)
                    .color(p.text_secondary)
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        );
    }
    Section::new("Criticality levels", legend).view(p)
}

fn level_badge(level: Criticality, p: Palette) -> Element<'static, Message> {
    Tooltip::new(
        Badge::new(CriticalityLabels::name(level))
            .tone(tone(level))
            .view_fixed(p, BADGE_WIDTH),
        CriticalityLabels::help(level),
    )
    .view(p)
}

fn save_status(state: &TypesState, p: Palette) -> Element<'_, Message> {
    match &state.save {
        Save::Idle => space().into(),
        Save::Pending | Save::Saving => text("Saving...").size(12).color(p.text_muted).into(),
        Save::Saved => text("Saved").size(12).color(p.success).into(),
    }
}

/// Whether Expand all and Collapse all have anything to do, counting sections and nested options.
fn bulk_toggle_enabled(config: &UiConfig) -> (bool, bool) {
    let collapsibles = TypeGroup::collapsibles();
    let open = collapsibles
        .iter()
        .filter(|(key, default_open)| config.ui_state_bool(key, *default_open))
        .count();
    (open < collapsibles.len(), open > 0)
}

fn toolbar<'a>(state: &'a TypesState, config: &UiConfig, p: Palette) -> Element<'a, Message> {
    let (can_expand, can_collapse) = bulk_toggle_enabled(config);
    let expand = small_button(
        p,
        "Expand all",
        ButtonKind::Ghost,
        can_expand.then_some(Message::ExpandAll),
    );
    let collapse = small_button(
        p,
        "Collapse all",
        ButtonKind::Ghost,
        can_collapse.then_some(Message::CollapseAll),
    );
    let search = SearchField::new("Search event types", &state.search, Message::Search).view(p);
    let reset = small_button(
        p,
        "Reset all to defaults",
        ButtonKind::Ghost,
        (state.editable() && !state.draft.all_default()).then_some(Message::ResetAll),
    );
    row![
        search,
        container(save_status(state, p)).width(Length::Fill),
        expand,
        collapse,
        reset
    ]
    .spacing(12)
    .align_y(Alignment::Center)
    .into()
}

fn kind_row(row_data: &Row, editable: bool, p: Palette) -> Element<'static, Message> {
    let kind = row_data.kind.clone();
    let setting = row_data.setting;

    let toggle_kind = kind.clone();
    let switch = toggle(p, setting.enabled)
        .size(18)
        .on_toggle_maybe(editable.then_some(move |on| Message::Toggle(toggle_kind.clone(), on)));

    let mut labels = column![
        text(event_kind_label(&kind))
            .size(14)
            .color(if setting.enabled {
                p.text
            } else {
                p.text_muted
            }),
        text(kind_description(&kind))
            .size(12)
            .color(p.text_secondary),
    ]
    .spacing(2)
    .width(Length::Fill);
    if setting.enabled && setting.criticality == Criticality::Alert {
        labels = labels.push(
            text("Your own alert rules still work separately; this adds an extra alert.")
                .size(12)
                .color(p.warning),
        );
    }

    let mut levels = row![].spacing(4).align_y(Alignment::Center);
    for level in CriticalityLabels::ALL {
        let selected = setting.criticality == level;
        let chip = small_button(
            p,
            CriticalityLabels::name(level),
            if selected {
                ButtonKind::Primary
            } else {
                ButtonKind::Ghost
            },
            editable.then(|| Message::Level(kind.clone(), level)),
        );
        levels = levels.push(Tooltip::new(chip, CriticalityLabels::help(level)).view(p));
    }

    let default_note = text(if row_data.default.enabled {
        format!(
            "Default: {}",
            CriticalityLabels::name(row_data.default.criticality)
        )
    } else {
        "Default: off".to_owned()
    })
    .size(12)
    .color(p.text_muted);
    let mut notes = column![default_note].spacing(2).width(110);
    if !row_data.excluded.is_empty() {
        notes = notes.push(
            text(format!("{} excluded", row_data.excluded.len()))
                .size(12)
                .color(p.text_secondary),
        );
    }
    let reset = small_button(
        p,
        "Reset to default",
        ButtonKind::Ghost,
        (editable && !row_data.is_default()).then(|| Message::ResetKind(kind.clone())),
    );

    row![switch, labels, levels, notes, reset,]
        .spacing(12)
        .align_y(Alignment::Center)
        .into()
}

fn throughput_threshold(state: &TypesState, editable: bool, p: Palette) -> Element<'_, Message> {
    let mut block = column![
        text("Throughput thresholds (Mbps)").size(13).color(p.text),
        text(format!(
            "High network throughput is recorded when an app's speed exceeds the threshold of an \
             enabled direction. Defaults {DEFAULT_COMBINED_THROUGHPUT_MBPS} combined and \
             {DEFAULT_THROUGHPUT_MBPS} each way, from {MIN_THROUGHPUT_MBPS} to \
             {MAX_THROUGHPUT_MBPS}. Needs full network monitoring, which requires the \
             Arcane Uplink service or elevated access."
        ))
        .size(12)
        .color(p.text_secondary),
    ]
    .spacing(6);
    for direction in DIRECTIONS {
        block = block.push(direction_row(state, direction, editable, p));
    }
    block.into()
}

/// Entries created from a pattern alone carry this key prefix.
const PATTERN_KEY_PREFIX: &str = "pattern:";

const EXCLUSION_PATTERNS_FEATURE: &str = "editable exclusion patterns";

/// What an empty pattern input suggests: the generated pattern of the stored path when there
/// is one (a service's name is not stored, so it is a placeholder).
fn pattern_placeholder(subject: ExclusionSubject, entry: &EntityExclusion) -> String {
    match (subject, entry.detail.as_deref()) {
        (ExclusionSubject::Service, Some(path)) => {
            ExclusionPattern::for_service(path, "<service name>")
        }
        (ExclusionSubject::App | ExclusionSubject::Path, Some(path)) => {
            ExclusionPattern::for_path(path)
        }
        _ => "Regular expression".to_owned(),
    }
}

fn exclusion_item(
    state: &TypesState,
    kind: &EventKind,
    subject: ExclusionSubject,
    entry: &EntityExclusion,
    with_editor: bool,
) -> ExclusionItem {
    let copy = ExclusionCopy(subject);
    let pattern_only = entry.key.starts_with(PATTERN_KEY_PREFIX);
    let title = if pattern_only {
        "Pattern".to_owned()
    } else {
        entry.label.clone()
    };
    let subtitle = match (&entry.detail, copy.shows_key(), &entry.pattern) {
        (Some(detail), _, _) => detail.clone(),
        (None, _, Some(pattern)) if pattern_only && !with_editor => pattern.clone(),
        (None, _, _) if pattern_only => String::new(),
        (None, true, _) => entry.key.clone(),
        (None, false, _) => String::new(),
    };
    let item = ExclusionItem::new(title, subtitle);
    if !with_editor {
        return item;
    }
    let input = state.pattern_input(kind, entry);
    let item = if entry.pattern.is_none() {
        item.tag("Exact match")
    } else {
        item
    };
    item.pattern(
        PatternField::new(input.text, pattern_placeholder(subject, entry)).error(input.error),
    )
}

/// The entities excluded from `kind`, each with an X that removes it and, when the service
/// supports patterns, a pattern input, or `None` for a kind without excludable entities.
/// Entities are also added from an event's details, since their keys are opaque.
fn exclusions_block<'a>(
    state: &'a TypesState,
    kind: &EventKind,
    editable: bool,
    p: Palette,
) -> Option<Element<'a, Message>> {
    let subject = kind.exclusion_subject()?;
    let copy = ExclusionCopy(subject);
    let with_editor = state.patterns_supported;
    let mut items: Vec<ExclusionItem> = state
        .draft
        .exclusions(kind)
        .iter()
        .map(|entry| exclusion_item(state, kind, subject, entry, with_editor))
        .collect();
    if with_editor {
        items.extend(state.blank_rows_of(kind).map(|input| {
            ExclusionItem::new("New pattern", "").pattern(
                PatternField::new(input.text.clone(), "Regular expression")
                    .error(input.error.clone()),
            )
        }));
    }
    let remove_kind = kind.clone();
    let mut list = ExclusionListView::new(items, move |index| {
        Message::RemoveExclusion(remove_kind.clone(), index)
    })
    .editable(editable)
    .empty_text(copy.empty());
    if with_editor {
        let edit_kind = kind.clone();
        list = list.editor(
            move |index, text| Message::EditPattern(edit_kind.clone(), index, text),
            Message::AddExclusion(kind.clone()),
        );
    }
    let mut block = column![
        text(copy.title()).size(13).color(p.text),
        text(copy.description(kind))
            .size(12)
            .color(p.text_secondary),
        list.view(p),
    ]
    .spacing(6);
    if let Some(refusal) = state.refusal(kind) {
        block = block.push(text(refusal).size(12).color(p.danger));
    }
    block = block.push(if with_editor {
        text("Patterns are regular expressions. Add one here, or from an event's details.")
            .size(12)
            .color(p.text_muted)
    } else {
        text(copy::feature_unsupported(EXCLUSION_PATTERNS_FEATURE))
            .size(12)
            .color(p.warning)
    });
    Some(block.into())
}

fn direction_row(
    state: &TypesState,
    direction: ThroughputDirection,
    editable: bool,
    p: Palette,
) -> Element<'_, Message> {
    let input_state = &state.thresholds[direction_slot(direction)];
    let enabled = state.draft.watch(direction).enabled;
    let switch = toggle(p, enabled)
        .size(18)
        .on_toggle_maybe(editable.then_some(move |on| Message::ThresholdEnabled(direction, on)));
    let input = text_input("1000", &input_state.text)
        .on_input_maybe(editable.then_some(move |text| Message::Threshold(direction, text)))
        .size(13)
        .padding([6, 10])
        .width(120)
        .style(p.text_input());
    let reset = small_button(
        p,
        "Reset to default",
        ButtonKind::Ghost,
        (editable && !state.draft.direction_is_default(direction))
            .then_some(Message::ResetThreshold(direction)),
    );
    let mut line = column![row![
        switch,
        text(direction_label(direction))
            .size(13)
            .color(p.text)
            .width(90),
        input,
        reset,
    ]
    .spacing(10)
    .align_y(Alignment::Center)]
    .spacing(4);
    if let Some(error) = &input_state.error {
        line = line.push(text(error).size(12).color(p.danger));
    }
    line.into()
}

fn system_files(state: &TypesState, editable: bool, p: Palette) -> Element<'_, Message> {
    let mut curated = column![text("Always watched").size(13).color(p.text),].spacing(2);
    for name in curated_paths() {
        curated = curated.push(text(*name).size(12).color(p.text_secondary));
    }
    let mut body = column![
        curated,
        path_list(
            state,
            WatchList::ExtraPaths,
            "Files and folders to watch in addition to the list above.",
            editable,
            p,
        ),
        path_list(
            state,
            WatchList::IgnorePaths,
            "Changes under these paths are not recorded. Paths that are always watched on this \
             system are not affected. A path with * or ? is a pattern.",
            editable,
            p,
        ),
    ]
    .spacing(14);
    if let Some(block) = exclusions_block(state, &EventKind::SystemFileChanged, editable, p) {
        body = body.push(block);
    }
    body.into()
}

fn path_list<'a>(
    state: &'a TypesState,
    list: WatchList,
    help: &'static str,
    editable: bool,
    p: Palette,
) -> Element<'a, Message> {
    let mut entries = column![].spacing(4);
    for (index, path) in state.draft.paths(list).iter().enumerate() {
        entries = entries.push(
            row![
                text(path).size(13).color(p.text).width(Length::Fill),
                small_button(
                    p,
                    "Remove",
                    ButtonKind::Ghost,
                    editable.then_some(Message::Remove(list, index)),
                ),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );
    }

    let input = text_input(PATH_PLACEHOLDER, &state.inputs[slot(list)])
        .on_input_maybe(editable.then_some(move |value| Message::Input(list, value)))
        .on_submit_maybe(editable.then_some(Message::Add(list)))
        .size(13)
        .padding([6, 10])
        .width(Length::Fill)
        .style(p.text_input());
    let action = |label: &'static str, message: Message| {
        small_button(p, label, ButtonKind::Ghost, editable.then_some(message))
    };
    let controls = row![
        input,
        action("Add", Message::Add(list)),
        action("Choose file...", Message::Browse(list, Browse::File)),
        action("Choose folder...", Message::Browse(list, Browse::Folder)),
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    let mut block = column![
        text(list_label(list)).size(13).color(p.text),
        text(help).size(12).color(p.text_secondary),
        entries,
        controls,
    ]
    .spacing(6);
    if let Some(error) = &state.input_errors[slot(list)] {
        block = block.push(text(error).size(12).color(p.danger));
    }
    block.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> TypesState {
        let mut state = TypesState::new();
        state.load = Load::Ready;
        state
    }

    #[test]
    fn the_page_has_six_group_sections_and_no_alert_raised_row() {
        let state = ready();
        let sections = group_sections(&state, &UiConfig::default(), Palette::default());
        assert_eq!(sections.len(), 6);
        assert!(state
            .draft
            .rows()
            .iter()
            .all(|row| !event_kind_label(&row.kind).contains("Alert raised")));
        let _ = tab(&state, Palette::default(), &UiConfig::default());
    }

    #[test]
    fn sections_build_with_all_open_and_all_closed_and_the_toolbar_follows() {
        let state = ready();
        let p = Palette::default();
        let mut config = UiConfig::default();
        for group in TypeGroup::ALL {
            config.set_ui_state_bool(group.section_key(), false, true);
        }
        assert_eq!(group_sections(&state, &config, p).len(), 6);
        let _ = toolbar(&state, &config, p);
        let _ = tab(&state, p, &config);
        assert_eq!(group_sections(&state, &UiConfig::default(), p).len(), 6);
        let _ = toolbar(&state, &UiConfig::default(), p);
    }

    #[test]
    fn expand_all_stays_enabled_while_only_a_nested_option_is_closed() {
        let mut config = UiConfig::default();
        let (can_expand, _) = bulk_toggle_enabled(&config);
        // Option bodies of Network and System files start closed by default.
        assert!(can_expand);
        for (key, default_open) in TypeGroup::collapsibles() {
            config.set_ui_state_bool(&key, true, default_open);
        }
        assert_eq!(bulk_toggle_enabled(&config), (false, true));
        let option = TypeGroup::option_key(&EventKind::NetworkFirstSeen);
        config.set_ui_state_bool(&option, false, TypeGroup::option_default_open(&option));
        assert_eq!(bulk_toggle_enabled(&config), (true, true));
    }

    #[test]
    fn a_filter_that_matches_one_group_shows_one_section() {
        let mut state = ready();
        state.search = "reachability".into();
        let sections = group_sections(&state, &UiConfig::default(), Palette::default());
        assert_eq!(sections.len(), 1);
    }

    #[test]
    fn a_filter_with_no_match_shows_no_sections_and_the_empty_state() {
        let mut state = ready();
        state.search = "no such event type".into();
        let sections = group_sections(&state, &UiConfig::default(), Palette::default());
        assert!(sections.is_empty());
        let _ = tab(&state, Palette::default(), &UiConfig::default());
    }

    #[test]
    fn every_level_of_an_editable_row_takes_focus_including_the_selected_one() {
        let state = ready();
        let row = &state.draft.rows()[0];
        let mut screen = crate::kit::test_screen::Screen::new(1200.0, 200.0);
        let survey = screen.survey(kind_row(row, true, Palette::default()));
        // The switch and the four levels; Reset to default is off for a default row.
        assert_eq!(survey.stops.len(), 1 + CriticalityLabels::ALL.len());
    }

    #[test]
    fn criticality_badges_share_one_width() {
        let p = Palette::default();
        let widths: Vec<_> = CriticalityLabels::ALL
            .into_iter()
            .map(|level| level_badge(level, p).as_widget().size().width)
            .collect();
        assert_eq!(widths.len(), CriticalityLabels::ALL.len());
        assert!(widths.iter().all(|width| *width == widths[0]));
    }

    #[test]
    fn only_kinds_with_options_get_a_body() {
        let state = ready();
        let p = Palette::default();
        let with_body: Vec<_> = state
            .draft
            .rows()
            .into_iter()
            .filter(|row| options_body(&state, &row.kind, true, p).is_some())
            .map(|row| row.kind)
            .collect();
        let expected: Vec<_> = state.draft.rows().into_iter().map(|row| row.kind).collect();
        assert_eq!(with_body, expected, "every known kind takes exclusions");
        assert!(with_body.contains(&EventKind::InstallAdded));
        assert!(with_body.contains(&EventKind::AgentUpdateAvailable));
        assert!(with_body.contains(&EventKind::SystemFileChanged));
    }

    #[test]
    fn a_kind_from_a_newer_service_is_excludable_by_its_source() {
        let state = ready();
        let other = EventKind::Other("future".into());
        let p = Palette::default();
        assert!(exclusions_block(&state, &other, true, p).is_some());
        assert!(options_body(&state, &other, true, p).is_some());
    }

    fn app_entry() -> EntityExclusion {
        EntityExclusion::new("app-1", "one.exe", Some("/opt/Tool/1.2/bin/one".into()))
    }

    #[test]
    fn a_legacy_row_shows_as_an_exact_match_with_the_generated_pattern_as_placeholder() {
        let kind = EventKind::NetworkFirstSeen;
        let state = ready();
        let item = exclusion_item(&state, &kind, ExclusionSubject::App, &app_entry(), true);
        assert_eq!(item.title, "one.exe");
        assert_eq!(item.subtitle, "/opt/Tool/1.2/bin/one");
        assert_eq!(item.tag.as_deref(), Some("Exact match"));
        let field = item.pattern.expect("an input");
        assert_eq!(field.value, "");
        assert_eq!(
            field.placeholder,
            ExclusionPattern::for_path("/opt/Tool/1.2/bin/one")
        );
        assert!(field.error.is_none());
    }

    #[test]
    fn a_service_placeholder_holds_the_program_pattern_and_a_service_name_slot() {
        let state = ready();
        let item = exclusion_item(
            &state,
            &EventKind::NetworkServiceFirstSeen,
            ExclusionSubject::Service,
            &app_entry(),
            true,
        );
        let placeholder = item.pattern.unwrap().placeholder;
        assert!(placeholder.contains(r"\|<service name>$"), "{placeholder}");
    }

    #[test]
    fn a_pattern_row_shows_its_pattern_in_the_input_or_as_text_when_read_only() {
        let kind = EventKind::SystemFileChanged;
        let entry =
            EntityExclusion::new("pattern:1", "^/etc/hosts$", None).with_pattern("^/etc/hosts$");
        let mut state = ready();
        state.patterns_supported = true;
        let editable = exclusion_item(&state, &kind, ExclusionSubject::Path, &entry, true);
        assert_eq!(editable.title, "Pattern");
        assert_eq!(editable.subtitle, "");
        assert!(editable.tag.is_none());
        assert_eq!(editable.pattern.unwrap().value, "^/etc/hosts$");
        let read_only = exclusion_item(&state, &kind, ExclusionSubject::Path, &entry, false);
        assert_eq!(read_only.subtitle, "^/etc/hosts$");
        assert!(read_only.pattern.is_none());
    }

    #[test]
    fn the_block_offers_the_editor_only_when_the_service_supports_patterns() {
        let p = Palette::default();
        let mut state = ready();
        let kind = EventKind::NetworkFirstSeen;
        state.draft.add_exclusion(&kind, app_entry());
        for supported in [false, true] {
            state.patterns_supported = supported;
            for editable in [false, true] {
                let _ = exclusions_block(&state, &kind, editable, p).expect("a block");
            }
        }
        let _ = options_body(&state, &EventKind::SystemFileChanged, true, p).expect("a body");
    }

    #[test]
    fn the_first_seen_kinds_render_the_ignore_switch() {
        let state = ready();
        for kind in [
            EventKind::NetworkFirstSeen,
            EventKind::NetworkServiceFirstSeen,
        ] {
            let _ = ignore_system(&state, &kind, true, Palette::default());
            let _ = ignore_system(&state, &kind, false, Palette::default());
        }
    }

    #[test]
    fn the_exclusions_block_builds_with_and_without_entries() {
        let p = Palette::default();
        use uplink_proto::events::{EntityExclusion, EventSettings};
        let mut state = ready();
        let kinds: Vec<_> = state
            .draft
            .rows()
            .into_iter()
            .map(|row| row.kind)
            .filter(EventKind::supports_exclusions)
            .collect();
        assert!(kinds.len() > 1);
        let _ = throughput_threshold(&state, true, p);
        for kind in &kinds {
            assert!(exclusions_block(&state, kind, true, p).is_some());
        }
        assert!(exclusions_block(&state, &EventKind::AgentUpdateAvailable, true, p).is_some());
        for count in [1, 3] {
            let mut settings = EventSettings::default();
            for kind in &kinds {
                for index in 0..count {
                    let entry = EntityExclusion::new(
                        format!("key-{index}"),
                        format!("name {index}"),
                        (index == 0).then(|| "/opt/tool".to_owned()),
                    );
                    settings = settings.with_exclusion(kind, entry);
                }
            }
            state.draft = super::super::Draft::new(settings);
            for kind in &kinds {
                for editable in [true, false] {
                    let _ = exclusions_block(&state, kind, editable, p).expect("a block");
                    let _ = options_body(&state, kind, editable, p).expect("a body");
                }
            }
            let _ = tab(&state, p, &UiConfig::default());
        }
    }

    #[test]
    fn the_throughput_body_lists_three_directions() {
        assert_eq!(DIRECTIONS.len(), 3);
        let state = ready();
        for direction in DIRECTIONS {
            let _ = direction_row(&state, direction, true, Palette::default());
        }
    }
}
