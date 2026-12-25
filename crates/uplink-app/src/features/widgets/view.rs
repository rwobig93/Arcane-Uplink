//! Widgets page layout.

use std::fmt;

use iced::widget::text::Wrapping;
use iced::widget::{
    column, container, mouse_area, pick_list, row, scrollable, text, toggler, Column, Row,
};
use iced::{Alignment, Element, Length, Padding};
use uplink_host::widgets::manager::WIDGET_NAME_MAX_CHARS;
use uplink_host::widgets::{WidgetMode, WidgetView};

use super::model::{
    default_label, mode_label, widget_label, BudgetText, DisplayChoice, ModeChoices, TileEditor,
    XWaylandOffer,
};
use super::{row_key, Message, State, TileEdit, ROW_DEFAULT_OPEN};
use crate::format::text::truncate_chars;
use crate::kit::badge::{Badge, Tone};
use crate::kit::chart::Tone as ChartTone;
use crate::kit::collapsible::Collapsible;
use crate::kit::color_picker::{swatch_button, ColorPicker, ColorPickerState};
use crate::kit::disclosure::Disclosure;
use crate::kit::empty_state::EmptyState;
use crate::kit::focus_button::focus_button;
use crate::kit::form;
use crate::kit::panel::Panel;
use crate::kit::tooltip::Tooltip;
use crate::shell::ctx::ViewCtx;
use crate::theme::{ButtonKind, Palette};
use crate::widgets::bodies::memory_grid::{MemorySettings, SHOW_PERCENT, SHOW_VALUE};
use crate::widgets::kind::WidgetKind;
use crate::widgets::lib::tiles::{tile_label, ChartScale};

/// Degrees a temperature bound moves per click.
const TEMP_STEP: i32 = 5;
/// Lines the colour picker up under the item preview, past the drag grip.
const PICKER_INDENT: f32 = 34.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct KindChoice(WidgetKind);

impl fmt::Display for KindChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.label())
    }
}

pub fn page<'a>(state: &'a State, ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    let mut content = column![text("Widgets").size(22).color(p.text)].spacing(14);
    if let Some(error) = &state.error {
        content = content.push(text(error.clone()).size(13).color(p.danger));
    }
    content = content
        .push(add_section(state, p))
        .push(list_section(state, ctx))
        .push(keep_open_section(state, ctx, p))
        .push(budget_section(state, p))
        .padding(20)
        .width(Length::Fill);
    scrollable(content).style(p.scrollable()).into()
}

fn hint<'a>(content: impl Into<String>, p: Palette) -> Element<'a, Message> {
    text(content.into()).size(12).color(p.text_secondary).into()
}

fn small_button<'a>(
    label: &str,
    message: Option<Message>,
    kind: ButtonKind,
    p: Palette,
) -> Element<'a, Message> {
    focus_button(p, text(label.to_owned()).size(13))
        .padding([5, 12])
        .on_press_maybe(message)
        .style(p.button(kind))
        .into()
}

/// The modes as exclusive buttons; unavailable ones stay listed but cannot be pressed.
fn mode_select<'a>(
    current: WidgetMode,
    choices: ModeChoices<'_>,
    on_pick: impl Fn(WidgetMode) -> Message,
    p: Palette,
) -> Element<'a, Message> {
    let mut buttons = row![].spacing(6).align_y(Alignment::Center);
    for mode in WidgetMode::ALL {
        let available = choices.is_available(mode);
        let kind = if mode == current {
            ButtonKind::Primary
        } else {
            ButtonKind::Ghost
        };
        buttons = buttons.push(small_button(
            &choices.option_label(mode),
            available.then(|| on_pick(mode)),
            kind,
            p,
        ));
    }
    let mut notes = Column::new().spacing(2);
    for line in choices.reasons().into_iter().chain(choices.notes()) {
        notes = notes.push(hint(line, p));
    }
    column![buttons, notes].spacing(4).into()
}

fn add_section<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    let kinds: Vec<KindChoice> = WidgetKind::ALL.into_iter().map(KindChoice).collect();
    let picker = pick_list(kinds, Some(KindChoice(state.add_kind)), |choice| {
        Message::PickKind(choice.0)
    })
    .text_size(13)
    .padding([6, 10])
    .style(p.pick_list())
    .menu_style(p.menu());
    let body = column![
        row![
            text("Layout").size(13).color(p.text_secondary),
            picker,
            small_button("Add widget", Some(Message::Add), ButtonKind::Primary, p),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
        row![text("Window behavior").size(13).color(p.text_secondary)]
            .push(mode_select(
                state.add_mode,
                ModeChoices(&state.overview.modes),
                Message::PickMode,
                p,
            ))
            .spacing(10),
        hint(state.add_kind.description(), p),
    ]
    .spacing(10);
    Panel::new(body).title("Add widget").view(p)
}

fn list_section<'a>(state: &'a State, ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    if state.overview.widgets.is_empty() {
        let empty = EmptyState::new("No widgets yet")
            .description("Add one above to place it on your desktop")
            .view(p);
        return Panel::new(empty).title("Your widgets").view(p);
    }
    let mut list = column![].spacing(12);
    for (index, widget) in state.overview.widgets.iter().enumerate() {
        list = list.push(widget_item(state, widget, index, ctx));
    }
    Panel::new(list).title("Your widgets").view(p)
}

/// Longest widget name shown in a row header before it is cut, so a narrow window keeps the
/// header buttons visible.
const NAME_MAX_CHARS: usize = 24;

pub(super) fn widget_item<'a>(
    state: &'a State,
    widget: &'a WidgetView,
    index: usize,
    ctx: &ViewCtx,
) -> Element<'a, Message> {
    let p = ctx.palette;
    let name = widget_label(widget, index);
    let header = row![
        container(
            text(truncate_chars(&name, NAME_MAX_CHARS).into_owned())
                .size(14)
                .wrapping(Wrapping::None)
        )
        .width(Length::Fill)
        .clip(true),
        Badge::new(if widget.open { "Open" } else { "Closed" })
            .tone(if widget.open {
                Tone::Success
            } else {
                Tone::Neutral
            })
            .view(p),
        widget_actions(widget, p),
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    let mut body = column![name_field(state, widget, index, p)].spacing(8);
    if let Some(effective) = widget.effective_mode.filter(|mode| *mode != widget.mode) {
        body = body.push(
            Badge::new(format!("Running as {}", mode_label(effective)))
                .tone(Tone::Warning)
                .view(p),
        );
    }
    if let Some(note) = &widget.mode_note {
        body = body.push(hint(note.clone(), p));
    }
    let id = widget.id.clone();
    body = body.push(
        row![
            text("Window behavior").size(13).color(p.text_secondary),
            mode_select(
                widget.mode,
                ModeChoices(&state.overview.modes),
                {
                    let id = id.clone();
                    move |mode| Message::SetMode(id.clone(), mode)
                },
                p,
            ),
        ]
        .spacing(10)
        .align_y(Alignment::Start),
    );
    if widget.mode == WidgetMode::Dock
        && ModeChoices(&state.overview.modes).is_available(WidgetMode::Dock)
    {
        body = body.push(display_picker(state, widget, p));
    }
    body = body.push(click_through_toggle(widget, p));
    body = body.push(smooth_animations_toggle(widget, p));
    if let Some(editor) = tile_editor(state, widget, ctx) {
        body = body.push(editor);
    }
    if let Some(switches) = memory_switches(widget, p) {
        body = body.push(switches);
    }
    let key = row_key(&widget.id);
    let open = ctx.config.ui_state_bool(&key, ROW_DEFAULT_OPEN);
    Collapsible::new(key, open, header, body).view(p, Message::Row)
}

/// The error for a rename draft that cannot be saved.
pub(super) fn name_error(draft: &str) -> Option<String> {
    (draft.trim().chars().count() > WIDGET_NAME_MAX_CHARS)
        .then(|| format!("Use {WIDGET_NAME_MAX_CHARS} characters or fewer"))
}

/// The rename field at the top of a row: Enter or Save keeps the name, Reset restores the
/// default label.
fn name_field<'a>(
    state: &State,
    widget: &WidgetView,
    index: usize,
    p: Palette,
) -> Element<'a, Message> {
    let draft = state.name_drafts.get(&widget.id);
    let current = widget.name.as_deref().unwrap_or_default();
    let value = draft.map_or(current, String::as_str);
    let error = name_error(value);
    let changed = draft.is_some_and(|d| d.trim() != current);
    let can_save = changed && error.is_none();
    let id = widget.id.clone();
    let input = form::input(p, &default_label(widget, index), value, {
        let id = id.clone();
        move |text| Message::NameInput(id.clone(), text)
    })
    .on_submit_maybe(can_save.then(|| Message::SaveName(id.clone())));
    column![
        row![
            text("Name").size(13).color(p.text_secondary),
            input,
            small_button(
                "Save",
                can_save.then(|| Message::SaveName(id.clone())),
                ButtonKind::Primary,
                p,
            ),
            small_button(
                "Reset",
                (widget.name.is_some() || draft.is_some()).then_some(Message::ResetName(id)),
                ButtonKind::Ghost,
                p,
            ),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
        form::error_slot(p, error),
    ]
    .into()
}

/// Where a docked widget goes. A display that is no longer connected stays listed, and the
/// widget docks on the main display until it is back.
fn display_picker<'a>(state: &State, widget: &WidgetView, p: Palette) -> Element<'a, Message> {
    let options = DisplayChoice::options(&state.displays, widget.monitor.as_deref());
    let selected = DisplayChoice::selected(&options, widget.monitor.as_deref());
    let id = widget.id.clone();
    let picker = pick_list(options, selected, move |choice: DisplayChoice| {
        Message::SetMonitor(id.clone(), choice.id)
    })
    .text_size(13)
    .padding([6, 10])
    .style(p.pick_list())
    .menu_style(p.menu());
    column![
        row![text("Display").size(13).color(p.text_secondary), picker]
            .spacing(10)
            .align_y(Alignment::Center),
        hint(
            "The widget spans the top of this display and other windows stay below it. A \
             display that is not connected uses the main display",
            p,
        ),
    ]
    .spacing(4)
    .into()
}

/// Open/Close and Remove in the row header, which stays visible while the row is collapsed.
fn widget_actions<'a>(widget: &WidgetView, p: Palette) -> Element<'a, Message> {
    row![
        small_button(
            if widget.open { "Close" } else { "Open" },
            Some(Message::SetOpen(widget.id.clone(), !widget.open)),
            ButtonKind::Ghost,
            p,
        ),
        small_button(
            "Remove",
            Some(Message::Remove(widget.id.clone())),
            ButtonKind::Danger,
            p,
        ),
    ]
    .spacing(10)
    .align_y(Alignment::Center)
    .into()
}

/// Click-through is also undone here, because the widget itself no longer takes a right-click.
fn click_through_toggle<'a>(widget: &WidgetView, p: Palette) -> Element<'a, Message> {
    let id = widget.id.clone();
    column![
        toggler(widget.click_through)
            .label("Let clicks pass through to windows below")
            .size(18)
            .text_size(13)
            .style(p.toggler())
            .on_toggle(move |enabled| Message::SetClickThrough(id.clone(), enabled)),
        hint(
            "Right-click stops working on the widget while this is on",
            p
        ),
    ]
    .spacing(4)
    .into()
}

fn smooth_animations_toggle<'a>(widget: &WidgetView, p: Palette) -> Element<'a, Message> {
    let id = widget.id.clone();
    column![
        toggler(widget.smooth_animations)
            .label("Smooth animations")
            .size(18)
            .text_size(13)
            .style(p.toggler())
            .on_toggle(move |enabled| Message::SetSmoothAnimations(id.clone(), enabled)),
        hint(
            "Eases rings and scrolls charts. Off shows values as they arrive and uses less CPU. \
             Reduced motion in Appearance turns it off for every widget",
            p
        ),
    ]
    .spacing(4)
    .into()
}

/// The legend switches of the memory grid; `None` for every other kind.
pub(super) fn memory_switches<'a>(widget: &WidgetView, p: Palette) -> Option<Element<'a, Message>> {
    if WidgetKind::from_id(&widget.kind) != Some(WidgetKind::MemoryGrid) {
        return None;
    }
    let settings = MemorySettings::parse(&widget.settings);
    let switch = |label: &'static str, key: &'static str, on: bool| {
        let id = widget.id.clone();
        toggler(on)
            .label(label)
            .size(18)
            .text_size(13)
            .style(p.toggler())
            .on_toggle(move |on| Message::MemorySwitch(id.clone(), key, on))
    };
    Some(
        column![
            switch("Show percentage", SHOW_PERCENT, settings.show_percent),
            switch("Show value", SHOW_VALUE, settings.show_value),
        ]
        .spacing(4)
        .into(),
    )
}

const XWAYLAND_TIP: &str = "Widgets can stay on top and be positioned, but fractional scaling may look blurry and input methods may behave differently.";

/// The switch that runs the app through XWayland, with its trade-off in a tooltip and the
/// restart it needs.
fn xwayland_option<'a>(offer: XWaylandOffer, p: Palette) -> Element<'a, Message> {
    let switch = toggler(offer.enabled)
        .label("Use XWayland so widgets can stay on top")
        .size(18)
        .text_size(13)
        .style(p.toggler())
        .on_toggle_maybe(offer.can_toggle().then_some(Message::UseXWayland));
    let mut option = column![Tooltip::new(switch, XWAYLAND_TIP).view(p)].spacing(4);
    if !offer.available {
        option = option.push(hint(
            "XWayland is not available in this session, so this cannot be turned on",
            p,
        ));
    }
    if offer.restart_needed {
        option = option.push(
            text("Restart Arcane Uplink to apply this change")
                .size(12)
                .color(p.warning),
        );
    }
    option.into()
}

fn tile_editor<'a>(
    state: &'a State,
    widget: &'a WidgetView,
    ctx: &ViewCtx,
) -> Option<Element<'a, Message>> {
    let p = ctx.palette;
    let kind = WidgetKind::from_id(&widget.kind)?;
    let editor = TileEditor::new(kind, &widget.settings, state.feed.snapshot.as_deref())?;
    let snapshot = state.feed.snapshot.as_deref();
    let id = widget.id.clone();
    let open = state.expanded.contains(&widget.id);

    let mut body = column![].spacing(8);
    if editor.picker.chart_scale_applies {
        let scale = editor.chart_scale.unwrap_or(ChartScale::Absolute);
        let mut scale_row = row![text("Chart scale").size(13).color(p.text_secondary)]
            .spacing(8)
            .align_y(Alignment::Center);
        for (option, label) in [
            (
                ChartScale::Absolute,
                "Fixed (0-100% or set range for temperatures)",
            ),
            (ChartScale::Dynamic, "Automatic"),
        ] {
            scale_row = scale_row.push(small_button(
                label,
                Some(Message::Tiles(id.clone(), TileEdit::Scale(option))),
                if option == scale {
                    ButtonKind::Primary
                } else {
                    ButtonKind::Ghost
                },
                p,
            ));
        }
        body = body.push(scale_row);
        if editor.has_temperature_tile() && scale == ChartScale::Absolute {
            let range = editor.temp_range;
            let mut range_row = row![text("Temperature range").size(13).color(p.text_secondary)]
                .spacing(8)
                .align_y(Alignment::Center);
            for (upper, value) in [(false, range.min), (true, range.max)] {
                range_row = range_row
                    .push(small_button(
                        "-",
                        Some(Message::Tiles(
                            id.clone(),
                            TileEdit::TempBound(upper, -TEMP_STEP),
                        )),
                        ButtonKind::Ghost,
                        p,
                    ))
                    .push(
                        text(format!("{} \u{00B0}C", value.round()))
                            .size(13)
                            .color(p.text),
                    )
                    .push(small_button(
                        "+",
                        Some(Message::Tiles(
                            id.clone(),
                            TileEdit::TempBound(upper, TEMP_STEP),
                        )),
                        ButtonKind::Ghost,
                        p,
                    ));
                if !upper {
                    range_row = range_row.push(text("to").size(13).color(p.text_secondary));
                }
            }
            body = body.push(range_row);
        }
    }

    if editor.has_network_tile() {
        body = body.push(network_options(&id, &editor, p));
    }

    let drag = state.drag.as_ref().filter(|drag| drag.widget == widget.id);
    let previews = state.previews.get(&widget.id);
    let last = editor.selected.len().saturating_sub(1);
    for (index, tile) in editor.selected.iter().enumerate() {
        let label = tile_label(tile, snapshot);
        let preview_box: Element<'a, Message> = match previews
            .and_then(|list| list.get(index))
            .and_then(Option::as_ref)
        {
            Some(preview) => preview.view(&p, ctx.clock),
            None => text(format!("{label} (not detected)"))
                .size(11)
                .color(p.text_muted)
                .into(),
        };
        let size = editor.picker.preview_size;
        let preview = container(preview_box)
            .width(size.width)
            .height(size.height)
            .clip(true);
        let grip = mouse_area(
            container(text("\u{2630}").size(16).color(p.text_secondary)).padding([0, 6]),
        )
        .on_press(Message::DragStart(id.clone(), tile.clone()))
        .interaction(iced::mouse::Interaction::Grab);
        let picker = state
            .color_picker
            .as_ref()
            .filter(|open| open.widget == widget.id && &open.tile == tile);
        let dragging = drag.is_some_and(|d| &d.tile == tile);
        let target =
            drag.is_some_and(|d| d.over.as_deref() == Some(tile.as_str()) && &d.tile != tile);
        let line = row![
            grip,
            preview,
            toggler(true)
                .label(label)
                .size(18)
                .text_size(13)
                .style(p.toggler())
                .on_toggle({
                    let (id, tile) = (id.clone(), tile.clone());
                    move |_| Message::Tiles(id.clone(), TileEdit::Toggle(tile.clone()))
                })
                .width(Length::Fill),
            Tooltip::new(
                swatch_button(
                    editor.effective_color(tile, &p),
                    picker.is_some(),
                    Some(Message::ToggleColorPicker(id.clone(), tile.clone())),
                    p,
                ),
                "Item color",
            )
            .view(p),
            small_button(
                "\u{2191}",
                (index > 0).then(|| Message::Tiles(id.clone(), TileEdit::MoveBy(tile.clone(), -1))),
                ButtonKind::Ghost,
                p,
            ),
            small_button(
                "\u{2193}",
                (index < last)
                    .then(|| Message::Tiles(id.clone(), TileEdit::MoveBy(tile.clone(), 1))),
                ButtonKind::Ghost,
                p,
            ),
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        let background = if target {
            p.accent
        } else if dragging {
            p.border
        } else {
            p.raised
        };
        let framed = container(line).padding(4).width(Length::Fill).style(p.fill(
            crate::theme::color::with_alpha(background, if target { 0.18 } else { 0.4 }),
            8.0,
        ));
        body = body.push(mouse_area(framed).on_enter(Message::DragOver(id.clone(), tile.clone())));
        if let Some(open) = picker {
            body = body.push(color_picker(
                &open.picker,
                editor.color_for(tile).is_some(),
                p,
            ));
        }
    }

    if !editor.addable.is_empty() {
        let mut addable = column![hint("Items you can add", p)].spacing(4);
        for tile in &editor.addable {
            addable = addable.push(
                toggler(false)
                    .label(tile_label(tile, snapshot))
                    .size(18)
                    .text_size(13)
                    .style(p.toggler())
                    .on_toggle({
                        let (id, tile) = (id.clone(), tile.clone());
                        move |_| Message::Tiles(id.clone(), TileEdit::Toggle(tile.clone()))
                    }),
            );
        }
        body = body.push(addable);
    }

    Some(Disclosure::new("Items to show", open, Message::ToggleTiles(id), body).view(p))
}

const LAST_INTERFACE_TIP: &str = "At least one interface must stay on";

/// The network scale choice and one pill per interface for the aggregate network items; the
/// last pill that is on cannot be switched off.
fn network_options<'a>(widget: &str, editor: &TileEditor, p: Palette) -> Element<'a, Message> {
    let scale_button = |label: &str, absolute: bool| {
        small_button(
            label,
            Some(Message::Tiles(
                widget.to_owned(),
                TileEdit::NetworkAbsolute(absolute),
            )),
            if editor.network_absolute == absolute {
                ButtonKind::Primary
            } else {
                ButtonKind::Ghost
            },
            p,
        )
    };
    let scale_row = row![
        text("Network scale").size(13).color(p.text_secondary),
        scale_button("Automatic", false),
        scale_button("Absolute (0 to link maximum)", true),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    let mut options = column![scale_row].spacing(8);
    if !editor.interfaces.is_empty() {
        let mut pills = Row::new().spacing(6).align_y(Alignment::Center);
        for name in &editor.interfaces {
            let on = editor.interface_on(name);
            let locked = on && !editor.can_turn_off_interface(name);
            let pill = small_button(
                name,
                (!locked).then(|| {
                    Message::Tiles(widget.to_owned(), TileEdit::NetworkInterface(name.clone()))
                }),
                if on {
                    ButtonKind::Primary
                } else {
                    ButtonKind::Ghost
                },
                p,
            );
            pills = pills.push(if locked {
                Tooltip::new(pill, LAST_INTERFACE_TIP).view(p)
            } else {
                pill
            });
        }
        options = options
            .push(
                text("Interfaces added together by Network In and Network Out")
                    .size(13)
                    .color(p.text_secondary),
            )
            .push(pills.wrap());
    }
    options.into()
}

/// The theme colours offered as quick picks.
const QUICK_PICKS: [(ChartTone, &str); 7] = [
    (ChartTone::Accent, "Accent"),
    (ChartTone::Accent2, "Second accent"),
    (ChartTone::Success, "Success"),
    (ChartTone::Warning, "Warning"),
    (ChartTone::Danger, "Danger"),
    (ChartTone::Info, "Info"),
    (ChartTone::Muted, "Muted"),
];

/// The colour picker shown under an item row; `has_color` enables Reset.
fn color_picker<'a>(
    picker: &'a ColorPickerState,
    has_color: bool,
    p: Palette,
) -> Element<'a, Message> {
    let picks = QUICK_PICKS.map(|(tone, label)| (label, tone.color(&p)));
    let body = column![
        ColorPicker::new(picker, Message::ColorPicker)
            .quick_picks(picks)
            .reset(has_color)
            .view(p),
        hint(
            "Theme colors are saved as they look now and do not follow later theme changes. \
             Reset returns to the default color. Gauges still show the warning and danger colors",
            p,
        ),
    ]
    .spacing(6);
    container(body)
        .padding(Padding::ZERO.left(PICKER_INDENT).top(4.0).bottom(8.0))
        .width(Length::Fill)
        .into()
}

fn keep_open_section<'a>(state: &'a State, ctx: &ViewCtx, p: Palette) -> Element<'a, Message> {
    let mut body = column![
        toggler(state.overview.keep_open_when_main_closed)
            .label("Keep widgets open while the app is in the tray")
            .size(18)
            .text_size(13)
            .style(p.toggler())
            .on_toggle(Message::KeepOpen),
        hint(
            "Widgets stay open after you close the window only when \"Closing the window keeps \
             Arcane Uplink running in the tray\" is on (Settings > OS). When this is off, \
             widgets hide with the main window and come back when it is shown",
            p,
        ),
    ]
    .spacing(8);
    if state.overview.hidden {
        body = body.push(hint(
            "Widgets are hidden. Choose Show widgets in the tray menu to bring them back",
            p,
        ));
    }
    let offer = XWaylandOffer::current(ctx.config.use_xwayland);
    if offer.visible {
        body = body.push(xwayland_option(offer, p));
    }
    Panel::new(body).title("Behavior").view(p)
}

fn budget_section<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    let open = state.overview.widgets.iter().filter(|w| w.open).count();
    let budget = BudgetText::new(open);
    let mut body = column![text(budget.summary).size(13), hint(budget.per_widget, p),].spacing(6);
    if let Some(feed) = budget.shared_feed {
        body = body.push(hint(feed, p));
    }
    Panel::new(body).title("Resource budget").view(p)
}
