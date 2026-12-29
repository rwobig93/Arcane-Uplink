//! Rendering for the appearance tab.

use std::borrow::Cow;

use iced::widget::{column, container, row, scrollable, space, text, text_input, Row};
use iced::{Alignment, Background, Border, Color, Element, Length, Size, Theme};

use super::hsv::Channel;
use super::roles::{Role, GROUPS};
use super::{Card, Editor, Message, State};
use crate::config::{BackgroundSpeed, ControlFill, Renderer, TitleBar, TrayBadgeColours, UiConfig};
use crate::features::settings::{general, hardware};
use crate::kit::badge::Badge;
use crate::kit::focus_button::focus_button;
use crate::kit::icon::Icon;
use crate::kit::modal::{self, Modal, ModalSize};
use crate::kit::panel::Panel;
use crate::kit::slider::focus_slider;
use crate::kit::toggle::toggle;
use crate::kit::tooltip::Tooltip;
use crate::platform::renderer::RendererInfo;
use crate::platform::window_shape::CornerSupport;
use crate::scale::AppScale;
use crate::shell::app::MAIN_MIN_SIZE;
use crate::shell::ctx::ViewCtx;
use crate::shell::rounded_surface::RoundedSurface;
use crate::theme::color::parse_hex;
use crate::theme::{ButtonKind, Palette};

const CARD_WIDTH: f32 = 176.0;
const LABEL_WIDTH: f32 = 130.0;

const REDUCED_MOTION_NOTE: &str = if cfg!(windows) {
    "With reduced motion turned on in Windows, the background stays still."
} else {
    "With reduced motion turned on in your system settings, the background stays still."
};

pub(super) fn page<'a>(
    state: &'a State,
    ctx: &ViewCtx,
    hardware: &'a hardware::State,
) -> Element<'a, Message> {
    let p = ctx.palette;
    let mut sections = column![gallery(
        state,
        ctx.config.theme_id.as_str(),
        ctx.config.background_speed,
        ctx.config.control_fill,
        ctx.config.tray_badge_colours,
        p
    )]
    .spacing(16);
    sections = sections.push(window_panel(state, ctx, p));
    sections = sections.push(general::view(ctx).map(Message::Motion));
    sections = sections.push(hardware.view_disk(ctx).map(Message::Hardware));
    if !state.issues.is_empty() {
        sections = sections.push(issues_panel(state, p));
    }
    scrollable(container(sections).padding(16))
        .style(p.scrollable())
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

/// The theme editor with its confirmations over it.
pub(super) fn dialog<'a>(state: &'a State, ctx: &ViewCtx) -> Option<Element<'a, Message>> {
    let p = ctx.palette;
    let editor = state
        .editor
        .as_ref()
        .map(|editor| editor_dialog(modal::blank(), editor, ctx.window_size, p));
    let discard = (state.editor.is_some() && state.confirm_discard)
        .then(|| discard_dialog(modal::blank(), ctx.window_size, p));
    let delete = state.confirm_delete.as_ref().map(|id| {
        let name = state
            .cards
            .iter()
            .find(|c| &c.id == id)
            .map_or(id.as_str(), |c| c.name.as_str());
        let footer = row![
            space().width(Length::Fill),
            action("Cancel", Message::CancelDelete, ButtonKind::Ghost, p),
            action("Delete", Message::ConfirmDelete, ButtonKind::Danger, p),
        ]
        .spacing(8);
        let note = if &ctx.config.theme_id == id {
            "You are using this theme. Arcane Uplink will switch to Glass."
        } else {
            "The theme file will be deleted. This cannot be undone."
        };
        Modal::new(
            modal::blank(),
            column![
                text(format!("Delete \"{name}\"?")).size(14).color(p.text),
                text(note).size(13).color(p.text_secondary),
            ]
            .spacing(6),
            Message::CancelDelete,
        )
        .title("Delete theme")
        .footer(footer)
        .window_size(ctx.window_size)
        .view(p)
    });
    modal::layers([editor, discard, delete])
}

fn action<'a>(label: &str, message: Message, kind: ButtonKind, p: Palette) -> Element<'a, Message> {
    maybe_action(label, Some(message), kind, p)
}

fn maybe_action<'a>(
    label: &str,
    message: Option<Message>,
    kind: ButtonKind,
    p: Palette,
) -> Element<'a, Message> {
    let text_label = text(label.to_owned()).size(13);
    let content: Element<'a, Message> = match action_icon(label) {
        Some(icon) => row![icon.view(13.0, p.text), text_label]
            .spacing(6)
            .align_y(Alignment::Center)
            .into(),
        None => text_label.into(),
    };
    focus_button(p, content)
        .padding([5, 12])
        .on_press_maybe(message)
        .style(p.button(kind))
        .into()
}

/// Standard icon for the common toolbar verbs; other buttons stay text-only.
fn action_icon(label: &str) -> Option<Icon> {
    match label {
        "Duplicate" => Some(Icon::Copy),
        "Export" | "Export file" => Some(Icon::Download),
        "Edit" => Some(Icon::Pencil),
        "Delete" => Some(Icon::Trash),
        _ => None,
    }
}

fn gallery<'a>(
    state: &'a State,
    active: &str,
    speed: BackgroundSpeed,
    fill: ControlFill,
    badge: TrayBadgeColours,
    p: Palette,
) -> Element<'a, Message> {
    let cards: Vec<Element<'a, Message>> = state
        .cards
        .iter()
        .map(|card| card_view(card, card.id == active, p))
        .collect();
    let toolbar = row![
        text("Click a theme to use it. To change a built-in theme, duplicate it first.")
            .size(13)
            .color(p.text_secondary),
        space().width(Length::Fill),
        action("Import theme...", Message::Import, ButtonKind::Ghost, p),
    ]
    .align_y(Alignment::Center);
    let mut body = column![
        toolbar,
        Row::with_children(cards).spacing(14).wrap(),
        setting_row(
            "Background animation speed",
            "How fast the animated background moves. None keeps it still. Has no effect when Background effects is Off or Animations is Off.",
            choices(
                &[
                    (BackgroundSpeed::None, "None"),
                    (BackgroundSpeed::Slow, "Slow"),
                    (BackgroundSpeed::Normal, "Default"),
                    (BackgroundSpeed::Fast, "Fast"),
                ],
                speed,
                Message::BackgroundSpeed,
                p,
            ),
            p,
        ),
        text(REDUCED_MOTION_NOTE)
            .size(12)
            .color(p.text_secondary),
        setting_row(
            "Control fill",
            "How solid buttons, inputs and chips look. Glassy lets more of the surface behind them show through",
            choices(
                &ControlFill::ALL.map(|level| (level, level.label())),
                fill,
                Message::ControlFill,
                p,
            ),
            p,
        ),
        setting_row(
            "Tray badge colours",
            "Colours of the unread badge on the tray icon. High-contrast red ignores the theme.",
            choices(
                &TrayBadgeColours::ALL.map(|c| (c, c.label())),
                badge,
                Message::TrayBadgeColours,
                p,
            ),
            p,
        ),
    ]
    .spacing(12);
    if let Some(note) = crate::theme::glass::GlassState::restart_note() {
        body = body.push(text(note).size(12).color(p.warning));
    }
    Panel::new(body).title("Theme").view(p)
}

fn dot<'a>(color: Color) -> Element<'a, Message> {
    container(space())
        .width(Length::Fixed(8.0))
        .height(Length::Fixed(8.0))
        .style(move |_: &Theme| container::Style {
            background: Some(Background::Color(color)),
            border: Border {
                radius: 4.0.into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .into()
}

fn mini_preview<'a>(theme: &Palette) -> Element<'a, Message> {
    let t = *theme;
    let stripe = container(space())
        .width(Length::Fixed(34.0))
        .height(Length::Fixed(8.0))
        .style(move |_: &Theme| container::Style {
            background: Some(Background::Color(t.accent)),
            border: Border {
                radius: 4.0.into(),
                ..Default::default()
            },
            ..Default::default()
        });
    let panel = container(
        row![
            stripe,
            space().width(Length::Fill),
            dot(t.success),
            dot(t.warning),
            dot(t.danger),
        ]
        .spacing(4)
        .align_y(Alignment::Center),
    )
    .padding(8)
    .width(Length::Fill)
    .style(move |_: &Theme| container::Style {
        background: Some(Background::Color(t.panel)),
        border: Border {
            color: t.border,
            width: 1.0,
            radius: 6.0.into(),
        },
        ..Default::default()
    });
    container(panel)
        .padding(8)
        .width(Length::Fill)
        .height(Length::Fixed(58.0))
        .center_y(Length::Fixed(58.0))
        .style(move |_: &Theme| container::Style {
            background: Some(Background::Color(t.base)),
            border: Border {
                radius: 8.0.into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .into()
}

fn card_view<'a>(card: &'a Card, active: bool, p: Palette) -> Element<'a, Message> {
    let mut title = row![text(card.name.as_str()).size(14).color(p.text)]
        .spacing(6)
        .align_y(Alignment::Center);
    if card.custom {
        title = title.push(Badge::new("Custom").view(p));
    }
    let body = column![mini_preview(&card.palette), title].spacing(8);
    let select = focus_button(p, body)
        .padding(8)
        .ring_radius(8.0)
        .width(Length::Fixed(CARD_WIDTH))
        .on_press(Message::Select(card.id.clone()))
        .style(p.list_row(active));
    let actions: Vec<Element<'a, Message>> = tile_actions(card.custom)
        .into_iter()
        .map(|a| icon_action(a, card.id.clone(), p))
        .collect();
    let actions = Row::with_children(actions)
        .spacing(6)
        .width(Length::Fixed(CARD_WIDTH));
    column![select, actions].spacing(6).into()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TileAction {
    Duplicate,
    Export,
    Edit,
}

impl TileAction {
    fn icon(self) -> Icon {
        match self {
            Self::Duplicate => Icon::Copy,
            Self::Export => Icon::Download,
            Self::Edit => Icon::Pencil,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Duplicate => "Duplicate",
            Self::Export => "Export",
            Self::Edit => "Edit",
        }
    }

    fn message(self, id: String) -> Message {
        match self {
            Self::Duplicate => Message::Duplicate(id),
            Self::Export => Message::ExportResolved(id),
            Self::Edit => Message::Edit(id),
        }
    }
}

/// Actions shown under a theme tile; built-in themes cannot be edited in place.
fn tile_actions(custom: bool) -> Vec<TileAction> {
    let mut actions = vec![TileAction::Duplicate, TileAction::Export];
    if custom {
        actions.push(TileAction::Edit);
    }
    actions
}

fn icon_action<'a>(action: TileAction, id: String, p: Palette) -> Element<'a, Message> {
    let button = focus_button(p, action.icon().view(13.0, p.text))
        .padding([4, 10])
        .on_press(action.message(id))
        .style(p.button(ButtonKind::Ghost));
    Tooltip::new(button, action.label()).view(p)
}

fn choices<'a, T: Copy + PartialEq + 'a>(
    options: &[(T, &'static str)],
    current: T,
    message: fn(T) -> Message,
    p: Palette,
) -> Element<'a, Message> {
    let buttons: Vec<Element<'a, Message>> = options
        .iter()
        .map(|&(value, label)| {
            let kind = if value == current {
                ButtonKind::Primary
            } else {
                ButtonKind::Ghost
            };
            action(label, message(value), kind, p)
        })
        .collect();
    Row::with_children(buttons).spacing(8).into()
}

fn setting_row<'a>(
    title: &'a str,
    detail: impl text::IntoFragment<'a>,
    control: Element<'a, Message>,
    p: Palette,
) -> Element<'a, Message> {
    row![
        column![
            text(title).size(14).color(p.text),
            text(detail).size(12).color(p.text_secondary),
        ]
        .spacing(2)
        .width(Length::Fill),
        control,
    ]
    .spacing(16)
    .align_y(Alignment::Center)
    .into()
}

fn offered_scales(ctx: &ViewCtx) -> Vec<AppScale> {
    AppScale::offered(ctx.screen, MAIN_MIN_SIZE)
}

fn scale_label(percent: u16) -> &'static str {
    match percent {
        90 => "90%",
        110 => "110%",
        125 => "125%",
        150 => "150%",
        _ => "100%",
    }
}

/// Says so when the saved scale is too large for this screen.
fn scale_help(saved: u16, used: u16) -> Cow<'static, str> {
    let base =
        "Sizes text and controls in every window. Only the sizes that fit this screen are listed.";
    if saved > used {
        format!("{base} {saved}% does not fit it, so {used}% is used.").into()
    } else {
        base.into()
    }
}

fn window_panel<'a>(state: &State, ctx: &ViewCtx, p: Palette) -> Element<'a, Message> {
    let title_bar = choices(
        &[
            (TitleBar::Themed, "Match theme"),
            (TitleBar::System, "System"),
        ],
        ctx.config.title_bar,
        Message::TitleBar,
        p,
    );
    let renderer = choices(
        &[
            (Renderer::Auto, "Automatic"),
            (Renderer::Gpu, "GPU"),
            (Renderer::Software, "Software"),
        ],
        ctx.config.renderer,
        Message::Renderer,
        p,
    );
    let scales: Vec<(u16, &'static str)> = offered_scales(ctx)
        .into_iter()
        .map(|scale| (scale.percent(), scale_label(scale.percent())))
        .collect();
    let scale = choices(&scales, ctx.app_scale.percent(), Message::InterfaceScale, p);
    let info = RendererInfo::current();
    let running = if state.renderer_restart_pending(ctx.config.renderer) {
        format!(
            "Applies after a restart. Currently using {}.",
            info.backend_label()
        )
    } else {
        format!(
            "Software is slower but works on any computer. Changing this applies after a restart. Currently using {}.",
            info.backend_label()
        )
    };
    Panel::new(
        column![
            setting_row(
                "Interface scale",
                scale_help(ctx.config.interface_scale, ctx.app_scale.percent()),
                scale,
                p
            ),
            setting_row(
                "Window frame",
                "Match theme draws the window frame in the app theme; System uses the native frame. Applies immediately.",
                title_bar,
                p
            ),
            corners_row(ctx, p),
            container(space()).height(Length::Fixed(1.0)).width(Length::Fill).style(
                move |_: &Theme| container::Style {
                    background: Some(Background::Color(p.border)),
                    ..Default::default()
                }
            ),
            column![
                row![
                    text(crate::copy::GRAPHICS_MODE).size(14).color(p.text),
                    Badge::new("Requires restart").view(p),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                text(running).size(12).color(p.text_secondary),
                renderer,
            ]
            .spacing(8),
            container(space()).height(Length::Fixed(1.0)).width(Length::Fill).style(
                move |_: &Theme| container::Style {
                    background: Some(Background::Color(p.border)),
                    ..Default::default()
                }
            ),
            setting_row(
                "Smooth chart scrolling",
                "Main window charts glide between samples; turn off to save CPU. Widgets have their own setting",
                toggle(p, ctx.config.smooth_chart_scroll)
                    .size(18)
                    .on_toggle(Message::SmoothChartScroll)
                    .into(),
                p
            ),
        ]
        .spacing(12),
    )
    .title("Window")
    .view(p)
}

const LINUX_CORNERS_NOTE: &str =
    "On Linux this needs a desktop compositor and applies after a restart";
const WINDOWS_CORNERS_NOTE: &str =
    "On Windows turning it on needs the GPU graphics mode and applies after a restart";

/// What the setting needs on this platform, appended to its detail line.
fn corners_requirement() -> Option<&'static str> {
    if cfg!(target_os = "linux") {
        Some(LINUX_CORNERS_NOTE)
    } else if cfg!(windows) {
        Some(WINDOWS_CORNERS_NOTE)
    } else {
        None
    }
}

/// The detail line of the rounded corners setting: what the setting needs on this platform,
/// plus why a rounded window is square for now.
fn corners_detail(
    support: CornerSupport,
    rounded: bool,
    note: Option<&'static str>,
    requirement: Option<&'static str>,
) -> Cow<'static, str> {
    let base = match support {
        CornerSupport::Live => {
            "Rounds the corners of the app window; maximised windows stay square"
        }
        CornerSupport::AfterRestart if rounded => "Applies after a restart",
        CornerSupport::AfterRestart => {
            "Rounds the corners of the app window after the app restarts."
        }
        CornerSupport::Unavailable(reason) => reason,
    };
    let Some(requirement) = requirement else {
        return Cow::Borrowed(base);
    };
    let sentences: Vec<&str> = [Some(base), note, Some(requirement)]
        .into_iter()
        .flatten()
        .map(|s| s.trim_end_matches('.'))
        .collect();
    Cow::Owned(format!("{}.", sentences.join(". ")))
}

/// The rounded corners toggle and, while it is on, the radius slider. Systems that cannot shape
/// the window show the toggle disabled with the reason.
fn corners_row<'a>(ctx: &ViewCtx, p: Palette) -> Element<'a, Message> {
    const TITLE: &str = "Rounded window corners";
    let config = ctx.config;
    let toggle = toggle(p, config.rounded_corners).size(18);
    let support = RoundedSurface::support(config);
    let detail = corners_detail(
        support,
        config.rounded_corners,
        RoundedSurface::note(config),
        corners_requirement(),
    );
    if let CornerSupport::Unavailable(_) = support {
        return setting_row(TITLE, detail, toggle.into(), p);
    }
    let toggle = setting_row(
        TITLE,
        detail,
        toggle.on_toggle(Message::RoundedCorners).into(),
        p,
    );
    if !config.rounded_corners {
        return toggle;
    }
    let radius = config.effective_corner_radius();
    let slider = row![
        focus_slider(
            p,
            f32::from(UiConfig::CORNER_RADIUS_MIN)..=f32::from(UiConfig::CORNER_RADIUS_MAX),
            f32::from(radius),
            |radius| Message::CornerRadius(radius.round() as u8)
        )
        .step(1.0)
        .width(Length::Fixed(160.0)),
        text(format!("{radius} px")).size(13).color(p.text),
    ]
    .spacing(10)
    .align_y(Alignment::Center);
    column![
        toggle,
        setting_row(
            "Corner radius",
            "How far the corners curve, in pixels",
            slider.into(),
            p
        ),
    ]
    .spacing(12)
    .into()
}

fn issues_panel<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    let rows: Vec<Element<'a, Message>> = state
        .issues
        .iter()
        .map(|issue| {
            let file = issue
                .file
                .as_ref()
                .and_then(|path| path.file_name())
                .map_or_else(|| "theme".to_owned(), |n| n.to_string_lossy().into_owned());
            row![
                text(file)
                    .size(13)
                    .color(p.warning)
                    .width(Length::Fixed(190.0)),
                text(issue.message.as_str())
                    .size(13)
                    .color(p.text_secondary),
            ]
            .spacing(12)
            .into()
        })
        .collect();
    Panel::new(
        column![
            text("These theme files could not be loaded:")
                .size(12)
                .color(p.text_secondary),
            iced::widget::Column::with_children(rows).spacing(6),
        ]
        .spacing(8),
    )
    .title("Themes that could not be loaded")
    .view(p)
}

fn discard_dialog<'a>(
    base: Element<'a, Message>,
    window_size: Option<Size>,
    p: Palette,
) -> Element<'a, Message> {
    let footer = row![
        space().width(Length::Fill),
        action("Keep editing", Message::KeepEditing, ButtonKind::Ghost, p),
        action("Discard", Message::DiscardChanges, ButtonKind::Danger, p),
    ]
    .spacing(8);
    Modal::new(
        base,
        column![
            text("Discard unsaved changes?").size(14).color(p.text),
            text("Your edits to this theme will be lost.")
                .size(13)
                .color(p.text_secondary),
        ]
        .spacing(6),
        Message::KeepEditing,
    )
    .title("Unsaved changes")
    .footer(footer)
    .window_size(window_size)
    .view(p)
}

fn editor_dialog<'a>(
    base: Element<'a, Message>,
    editor: &'a Editor,
    window_size: Option<Size>,
    p: Palette,
) -> Element<'a, Message> {
    let dirty = editor.dirty();
    let footer = row![
        maybe_action(
            "Save",
            dirty.then_some(Message::Save),
            ButtonKind::Primary,
            p
        ),
        maybe_action(
            "Revert",
            dirty.then_some(Message::Revert),
            ButtonKind::Ghost,
            p
        ),
        action("Export file", Message::ExportDraft, ButtonKind::Ghost, p),
        space().width(Length::Fill),
        action("Delete", Message::AskDelete, ButtonKind::Danger, p),
    ]
    .spacing(8);
    Modal::new(
        base,
        modal::body(p, editor_body(editor, p)),
        Message::RequestCloseEditor,
    )
    .title("Edit theme")
    .size(ModalSize::Wide)
    .anchored(true)
    .footer(footer)
    .window_size(window_size)
    .view(p)
}

fn editor_body<'a>(editor: &'a Editor, p: Palette) -> Element<'a, Message> {
    let dirty = editor.dirty();
    let header = row![
        text("Name")
            .size(13)
            .color(p.text_secondary)
            .width(Length::Fixed(LABEL_WIDTH)),
        text_input("Theme name", editor.draft.name())
            .on_input(Message::SetName)
            .style(p.text_input())
            .size(13)
            .width(Length::Fixed(260.0)),
        space().width(Length::Fill),
        if dirty {
            text("You have unsaved changes").size(12).color(p.warning)
        } else {
            text("All changes saved").size(12).color(p.text_secondary)
        },
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    let mut roles = column![].spacing(14);
    for group in GROUPS {
        let mut block = column![text(group.label).size(13).color(p.text_secondary)].spacing(6);
        for &role in group.roles {
            block = block.push(role_row(editor, role, p));
        }
        roles = roles.push(block);
    }

    let tint_note = if RendererInfo::current().glass_capable {
        "How strongly the theme tints the blurred background."
    } else {
        "Not available: the blur effect needs graphics-card rendering (see Graphics mode)."
    };
    let effects = column![
        text("Effects").size(13).color(p.text_secondary),
        value_slider(
            "Effect strength",
            "How strong glows and background animations are.",
            editor.spec.effects.intensity,
            2.0,
            Some(Message::Intensity),
            p
        ),
        value_slider(
            "Glass tint",
            tint_note,
            editor.spec.glass.tint_alpha,
            1.0,
            RendererInfo::current()
                .glass_capable
                .then_some(Message::TintAlpha as fn(f32) -> Message),
            p
        ),
    ]
    .spacing(8);

    column![header, roles, effects].spacing(16).into()
}

fn role_row<'a>(editor: &'a Editor, role: Role, p: Palette) -> Element<'a, Message> {
    let color = role.get(&editor.spec.palette);
    let selected = editor.selected == Some(role);
    let hex = editor.hex_text(role);
    let valid = parse_hex(hex.trim()).is_ok();
    let swatch = focus_button(p, space())
        .width(Length::Fixed(34.0))
        .height(Length::Fixed(22.0))
        .on_press(Message::PickRole(role))
        .style(p.swatch(color, selected));
    let input = text_input("#rrggbb", &hex)
        .on_input(move |text| Message::HexInput(role, text))
        .size(13)
        .width(Length::Fixed(120.0))
        .style(move |theme: &Theme, status| {
            let mut style = p.text_input()(theme, status);
            if !valid {
                style.border.color = p.danger;
            }
            style
        });
    let line = row![
        swatch,
        text(role.label())
            .size(13)
            .color(p.text)
            .width(Length::Fixed(LABEL_WIDTH)),
        input,
    ]
    .spacing(10)
    .align_y(Alignment::Center);
    if !selected {
        return line.into();
    }
    let hsv = editor.hsv_for(role);
    let mut sliders = row![].spacing(14);
    for channel in Channel::ALL {
        let step = if channel == Channel::Hue {
            1.0_f32
        } else {
            0.01_f32
        };
        sliders = sliders.push(
            row![
                text(channel.label()).size(12).color(p.text_secondary),
                focus_slider(p, 0.0..=channel.max(), hsv.get(channel), move |v| {
                    Message::Hsv(role, channel, v)
                })
                .step(step)
                .width(Length::Fixed(110.0)),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        );
    }
    column![line, container(sliders).padding([0, 44])]
        .spacing(6)
        .into()
}

fn value_slider<'a>(
    label: &'a str,
    detail: &'a str,
    value: f32,
    max: f32,
    on_change: Option<fn(f32) -> Message>,
    p: Palette,
) -> Element<'a, Message> {
    let enabled = on_change.is_some();
    let change = on_change.unwrap_or(|_| Message::Noop);
    let tone = if enabled { p.text } else { p.text_muted };
    row![
        column![
            text(label).size(13).color(tone),
            text(detail).size(12).color(p.text_secondary),
        ]
        .spacing(2)
        .width(Length::Fixed(260.0)),
        focus_slider(p, 0.0..=max, value, change)
            .enabled(enabled)
            .step(0.01_f32)
            .width(Length::Fixed(220.0)),
        text(format!("{value:.2}")).size(13).color(tone),
    ]
    .spacing(14)
    .align_y(Alignment::Center)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::window_shape::SYSTEM_FRAME_REASON;
    use crate::shell::rounded_surface;

    #[test]
    fn theme_cards_build_active_and_inactive() {
        let card = Card {
            id: "t".into(),
            name: "Theme".into(),
            palette: Palette::default(),
            custom: true,
        };
        let _ = card_view(&card, true, Palette::default());
        let _ = card_view(&card, false, Palette::default());
    }

    fn sample_editor() -> Editor {
        use crate::features::settings::appearance::draft::{ParentIndex, ThemeDraft};
        use crate::theme::ThemeRegistry;

        let registry = ThemeRegistry::builtin();
        let draft = ThemeDraft::duplicate(registry.get("glass"), &|_| false);
        let spec = draft
            .resolve(&ParentIndex::from_registry(&registry))
            .unwrap();
        Editor {
            saved: draft.raw(),
            draft,
            spec,
            selected: Some(Role::Accent),
            hex: Default::default(),
            hsv: None,
        }
    }

    #[test]
    fn the_editor_and_confirm_dialogs_build_at_small_and_large_windows() {
        let p = Palette::default();
        let editor = sample_editor();
        for size in [
            None,
            Some(Size::new(600.0, 400.0)),
            Some(Size::new(1600.0, 1000.0)),
        ] {
            let base = || -> Element<'_, Message> { space().into() };
            let _ = editor_dialog(base(), &editor, size, p);
            let _ = discard_dialog(base(), size, p);
        }
    }

    #[test]
    fn built_in_tiles_have_two_actions() {
        assert_eq!(
            tile_actions(false),
            vec![TileAction::Duplicate, TileAction::Export]
        );
    }

    #[test]
    fn corner_details_elsewhere_are_the_plain_sentences() {
        assert_eq!(
            corners_detail(CornerSupport::Live, true, None, None),
            "Rounds the corners of the app window; maximised windows stay square"
        );
        assert_eq!(
            corners_detail(
                CornerSupport::Unavailable(SYSTEM_FRAME_REASON),
                true,
                None,
                None
            ),
            SYSTEM_FRAME_REASON
        );
    }

    #[test]
    fn corner_details_on_linux_always_say_what_the_setting_needs() {
        assert_eq!(
            corners_detail(CornerSupport::Live, true, None, Some(LINUX_CORNERS_NOTE)),
            "Rounds the corners of the app window; maximised windows stay square. On Linux this needs a desktop compositor and applies after a restart."
        );
        assert_eq!(
            corners_detail(
                CornerSupport::Live,
                true,
                Some(rounded_surface::COMPOSITOR_OFF_NOTE),
                Some(LINUX_CORNERS_NOTE)
            ),
            "Rounds the corners of the app window; maximised windows stay square. Square while the desktop compositor is off. On Linux this needs a desktop compositor and applies after a restart."
        );
        assert_eq!(
            corners_detail(CornerSupport::AfterRestart, true, None, Some(LINUX_CORNERS_NOTE)),
            "Applies after a restart. On Linux this needs a desktop compositor and applies after a restart."
        );
        assert_eq!(
            corners_detail(
                CornerSupport::Unavailable(rounded_surface::GPU_REASON),
                false,
                None,
                Some(LINUX_CORNERS_NOTE)
            ),
            "Rounded corners need the GPU graphics mode. On Linux this needs a desktop compositor and applies after a restart."
        );
    }

    #[test]
    fn custom_tiles_add_edit_and_all_have_labels() {
        let actions = tile_actions(true);
        assert_eq!(actions.len(), 3);
        assert!(actions.iter().all(|a| !a.label().is_empty()));
    }
}
