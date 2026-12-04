//! Rendering for the event types tab.

use iced::widget::{column, container, row, scrollable, space, text, text_input, toggler};
use iced::{Alignment, Element, Length};
use uplink_proto::events::{
    Criticality, ThroughputDirection, WatchList, DEFAULT_COMBINED_THROUGHPUT_MBPS,
    DEFAULT_THROUGHPUT_MBPS, MAX_THROUGHPUT_MBPS, MIN_THROUGHPUT_MBPS,
};

use super::super::view::criticality_tone as tone;
use super::model::{
    curated_paths, direction_label, kind_description, list_label, Row, TypeGroup, DIRECTIONS,
};
use super::{direction_slot, slot, Browse, Load, Message, Save, TypesState};
use crate::config::UiConfig;
use crate::copy::{event_kind_label, CriticalityLabels};
use crate::kit::badge::Badge;
use crate::kit::empty_state::EmptyState;
use crate::kit::focus_button::focus_button;
use crate::kit::panel::Panel;
use crate::kit::tooltip::Tooltip;
use crate::theme::{ButtonKind, Palette};

const PATH_PLACEHOLDER: &str = if cfg!(windows) {
    "Full path, for example C:\\Users\\..."
} else {
    "Full path, for example /home/..."
};

pub fn tab<'a>(state: &'a TypesState, p: Palette, _config: &UiConfig) -> Element<'a, Message> {
    if matches!(state.load, Load::Idle | Load::Loading) {
        return EmptyState::new("Loading event types...").view(p);
    }
    let editable = state.editable();
    let mut body = column![levels_panel(p), toolbar(state, p)].spacing(12);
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

    let rows = state.draft.rows();
    for group in TypeGroup::ALL {
        let mut section = column![].spacing(6);
        for row in rows.iter().filter(|row| row.group == group) {
            section = section.push(kind_row(row, editable, p));
        }
        if group == TypeGroup::Network {
            section = section.push(throughput_threshold(state, editable, p));
        }
        if group == TypeGroup::SystemFiles {
            section = section.push(system_files(state, editable, p));
        }
        body = body.push(column![text(group.label()).size(16).color(p.text), section].spacing(8));
    }
    scrollable(body.padding([0, 12]).width(Length::Fill))
        .style(p.scrollable())
        .height(Length::Fill)
        .into()
}

fn levels_panel(p: Palette) -> Element<'static, Message> {
    let mut legend = column![].spacing(6);
    for level in CriticalityLabels::ALL {
        let badge = Tooltip::new(
            Badge::new(CriticalityLabels::name(level))
                .tone(tone(level))
                .view(p),
            CriticalityLabels::help(level),
        )
        .view(p);
        legend = legend.push(
            row![
                badge,
                text(CriticalityLabels::help(level))
                    .size(13)
                    .color(p.text_secondary)
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        );
    }
    Panel::new(legend).title("Criticality levels").view(p)
}

fn save_status(state: &TypesState, p: Palette) -> Element<'_, Message> {
    match &state.save {
        Save::Idle => space().into(),
        Save::Pending | Save::Saving => text("Saving...").size(12).color(p.text_muted).into(),
        Save::Saved => text("Saved").size(12).color(p.success).into(),
        Save::Failed(error) => text(format!("Not saved. {error}"))
            .size(12)
            .color(p.danger)
            .into(),
        Save::Denied => text(denied_notice()).size(12).color(p.warning).into(),
    }
}

/// Shown when the service refuses a change that needs elevation; the draft
/// has already been put back. On Linux every event settings change asks for
/// administrator authorization, because the service can only weigh the change
/// against the stored settings after polkit has been asked.
fn denied_notice() -> &'static str {
    if cfg!(windows) {
        "Not saved: changing watched paths, turning off event types or lowering their criticality \
         needs Arcane Uplink started as administrator."
    } else {
        "Not saved: changing event settings needs administrator authorization."
    }
}

fn toolbar(state: &TypesState, p: Palette) -> Element<'_, Message> {
    let reset = focus_button(p, text("Reset all to defaults").size(12))
        .padding([4, 10])
        .style(p.button(ButtonKind::Ghost))
        .on_press_maybe(
            (state.editable() && !state.draft.all_default()).then_some(Message::ResetAll),
        );
    row![
        container(save_status(state, p)).width(Length::Fill),
        reset.width(Length::Shrink)
    ]
    .spacing(12)
    .align_y(Alignment::Center)
    .into()
}

fn kind_row(row_data: &Row, editable: bool, p: Palette) -> Element<'static, Message> {
    let kind = row_data.kind.clone();
    let setting = row_data.setting;

    let toggle_kind = kind.clone();
    let switch = toggler(setting.enabled)
        .size(18)
        .on_toggle_maybe(editable.then_some(move |on| Message::Toggle(toggle_kind.clone(), on)))
        .style(p.toggler());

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
        let kind_for_level = kind.clone();
        let chip = focus_button(p, text(CriticalityLabels::name(level)).size(12))
            .padding([3, 10])
            .style(p.button(if selected {
                ButtonKind::Primary
            } else {
                ButtonKind::Ghost
            }))
            .on_press_maybe(
                (editable && !selected).then_some(Message::Level(kind_for_level, level)),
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
    let reset = focus_button(p, text("Reset to default").size(12))
        .padding([3, 10])
        .style(p.button(ButtonKind::Ghost))
        .on_press_maybe(
            (editable && !row_data.is_default()).then(|| Message::ResetKind(kind.clone())),
        );

    row![
        switch,
        labels,
        levels,
        column![default_note].width(110),
        reset,
    ]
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
    Panel::new(block).view(p)
}

fn direction_row(
    state: &TypesState,
    direction: ThroughputDirection,
    editable: bool,
    p: Palette,
) -> Element<'_, Message> {
    let input_state = &state.thresholds[direction_slot(direction)];
    let enabled = state.draft.watch(direction).enabled;
    let switch = toggler(enabled)
        .size(18)
        .on_toggle_maybe(editable.then_some(move |on| Message::ThresholdEnabled(direction, on)))
        .style(p.toggler());
    let input = text_input("1000", &input_state.text)
        .on_input_maybe(editable.then_some(move |text| Message::Threshold(direction, text)))
        .size(13)
        .padding([6, 10])
        .width(120)
        .style(p.text_input());
    let reset = focus_button(p, text("Reset to default").size(12))
        .padding([5, 10])
        .style(p.button(ButtonKind::Ghost))
        .on_press_maybe(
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
    let content = column![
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
    Panel::new(content).view(p)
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
                focus_button(p, text("Remove").size(12))
                    .padding([2, 8])
                    .style(p.button(ButtonKind::Ghost))
                    .on_press_maybe(editable.then_some(Message::Remove(list, index))),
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
        focus_button(p, text(label).size(12))
            .padding([5, 10])
            .style(p.button(ButtonKind::Ghost))
            .on_press_maybe(editable.then_some(message))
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
