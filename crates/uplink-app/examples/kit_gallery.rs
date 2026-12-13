//! Manual review surface: every basic kit component, with a theme switcher and a reduced-motion
//! toggle. Run with `cargo run -p uplink-app --example kit_gallery`.

use std::time::{Duration, Instant};

use iced::widget::{column, container, row, scrollable, space, text, toggler};
use iced::{keyboard, theme, Alignment, Element, Font, Length, Subscription, Task, Theme};

use uplink_app::entity::plan::Approval;
use uplink_app::features::network::lib::geolocation::parse_pair;
use uplink_app::format::time::LocalOffset;
use uplink_app::kit::action_dialog::{
    awaiting_approval_body, AckState, ConfirmDialog, HolderPicker, ProgressPanel,
};
use uplink_app::kit::badge::{Badge, Tone};
use uplink_app::kit::chart::Tone as GaugeTone;
use uplink_app::kit::checkbox;
use uplink_app::kit::collapsible::{Collapsible, UiStateToggle};
use uplink_app::kit::color_picker::{
    swatch_button, ColorPicker, ColorPickerEvent, ColorPickerOutput, ColorPickerState,
};
use uplink_app::kit::combobox::{Combobox, ComboboxMessage, ComboboxState};
use uplink_app::kit::context_menu::{ContextMenu, MenuItem, MenuKey, MenuMessage};
use uplink_app::kit::coordinate_field::{self, CoordinateInput};
use uplink_app::kit::disclosure::Disclosure;
use uplink_app::kit::empty_state::EmptyState;
use uplink_app::kit::exclusion_list::{ExclusionItem, ExclusionList};
use uplink_app::kit::focus_button::focus_button;
use uplink_app::kit::form;
use uplink_app::kit::gauge::GaugeState;
use uplink_app::kit::gauge_card::GaugeCard;
use uplink_app::kit::icon::Icon;
use uplink_app::kit::last_updated::{self, LastUpdated};
use uplink_app::kit::list::{List, ListRow};
use uplink_app::kit::modal::{self, DismissSource, Modal, ModalSize};
use uplink_app::kit::pager::{self, PagerState};
use uplink_app::kit::panel::{Panel, Section};
use uplink_app::kit::skeleton::Skeleton;
use uplink_app::kit::snooze_dialog::{SnoozeDialog, SnoozeDraft, SnoozeMessage, SnoozeOption};
use uplink_app::kit::spinner::{Spinner, SpinnerSize};
use uplink_app::kit::stat_card::{StatCard, TrendDirection};
use uplink_app::kit::status_glyph::StatusGlyph;
use uplink_app::kit::table::{table, Column, TableMessage, TableState};
use uplink_app::kit::tabs::{TabItem, Tabs, TabsState};
use uplink_app::kit::time_scrubber::{
    self, ScrubBucket, ScrubSeries, ScrubSpan, ScrubberState, STEP_MS,
};
use uplink_app::kit::toast::{ToastHost, ToastKind, ToastMessage, ToastOptions};
use uplink_app::kit::tooltip::Tooltip;
use uplink_app::motion::{frames, MotionClock};
use uplink_app::theme::fonts;
use uplink_app::theme::{ButtonKind, Palette, ThemeRegistry, ThemeRuntime, DEFAULT_THEME_ID};

fn main() -> iced::Result {
    let mut app = iced::application(Gallery::new, Gallery::update, Gallery::view)
        .title("Arcane Uplink - Kit gallery")
        .subscription(Gallery::subscription)
        .theme(Gallery::theme)
        .style(Gallery::style)
        .default_font(Font::with_name("Inter"))
        .antialiasing(true)
        .window_size((1100.0, 820.0));
    for font in fonts::bundled() {
        app = app.font(font);
    }
    app.run()
}

#[derive(Debug, Clone)]
enum Message {
    Frame(Instant),
    Theme(String),
    ReducedMotion(bool),
    Tab(usize),
    FocusMove(bool),
    FocusInput(String),
    FocusPressed(&'static str),
    Key(keyboard::Key),
    ToggleDisclosure,
    Collapsible(UiStateToggle),
    Switch(bool),
    Checked(bool),
    CoordsChanged(String),
    CoordsSubmit,
    CoordsHelp(bool),
    OpenModal(bool),
    CloseModal,
    Toast(ToastKind),
    Toasts(ToastMessage),
    Combo(ComboboxMessage<String>),
    Menu(MenuMessage),
    SnoozeOpen(bool),
    Snooze(SnoozeMessage),
    /// Shows the sample action dialog with this index, or closes it.
    ActionDialog(Option<u8>),
    ListPicked(usize),
    Table(TableMessage),
    Pager(usize),
    PagerSize(usize),
    PagerStatic,
    ColorPicker(ColorPickerEvent),
    ColorSwatch,
    ScrubDrag(usize, i64),
    ScrubCommit,
    ScrubStep(usize, i32),
    ScrubLive(usize),
    ScrubSpan(usize, ScrubSpan),
}

const PAGER_SIZES: [usize; 3] = [25, 50, 100];
const PAGER_STATIC_TOTALS: [usize; 4] = [0, 20, 25, 26];

struct Gallery {
    theme: ThemeRuntime,
    clock: MotionClock,
    reduced: bool,
    tabs: TabsState,
    tab_items: Vec<TabItem>,
    toasts: ToastHost,
    combo: ComboboxState<String>,
    disclosure_open: bool,
    collapsible_open: bool,
    collapsible_switch: bool,
    checked: bool,
    coords: CoordinateInput,
    modal: Option<bool>,
    menu: ContextMenu<&'static str>,
    menu_hovered: Option<usize>,
    menu_picked: Option<&'static str>,
    focus_input: String,
    focus_pressed: Option<&'static str>,
    snooze_open: bool,
    snooze: SnoozeDraft,
    action_dialog: Option<u8>,
    action_progress: ProgressPanel,
    snooze_presets: Vec<SnoozeOption>,
    list_picked: usize,
    table: TableState,
    table_rows: Vec<(u32, &'static str)>,
    table_columns: Vec<Column<(u32, &'static str), Message>>,
    gauges: [GaugeState; 3],
    pager: PagerState,
    color: ColorPickerState,
    color_custom: bool,
    scrubbers: Vec<(&'static str, ScrubberState)>,
}

impl Gallery {
    fn new() -> Self {
        let now = Instant::now();
        let table_rows: Vec<(u32, &'static str)> = (1..=40)
            .map(|i| (i, ["alpha", "bravo", "charlie", "delta"][i as usize % 4]))
            .collect();
        let table_columns = vec![
            Column::new("id", "Id", table_id_cell)
                .fixed(80.0)
                .sortable(|a, b| a.0.cmp(&b.0)),
            Column::new("name", "Name", table_name_cell)
                .fill(1)
                .sortable(|a, b| a.1.cmp(b.1)),
        ];
        let mut table_state = TableState::default();
        table_state.apply(&table_rows, &table_columns);
        Self {
            theme: ThemeRuntime::new(ThemeRegistry::builtin(), DEFAULT_THEME_ID, now),
            clock: MotionClock::new(now, false),
            reduced: false,
            tabs: TabsState::new(0),
            tab_items: vec![
                TabItem::new("Overview"),
                TabItem::new("Details"),
                TabItem::new("Disabled").disabled(true),
                TabItem::new("History"),
            ],
            toasts: ToastHost::new(),
            combo: ComboboxState::new(
                [
                    "CPU total",
                    "CPU core 0",
                    "CPU core 1",
                    "Memory used",
                    "Network eth0 rx",
                    "Network eth0 tx",
                    "Disk read",
                ]
                .map(String::from)
                .to_vec(),
            ),
            disclosure_open: false,
            collapsible_open: true,
            collapsible_switch: true,
            checked: true,
            coords: CoordinateInput::default(),
            modal: None,
            menu: sample_menu(),
            menu_hovered: None,
            menu_picked: None,
            focus_input: String::new(),
            focus_pressed: None,
            snooze_open: false,
            snooze: SnoozeDraft::default(),
            action_dialog: None,
            action_progress: sample_progress(),
            snooze_presets: vec![
                SnoozeOption::new("15 minutes", 15 * 60_000),
                SnoozeOption::new("1 hour", 60 * 60_000),
                SnoozeOption::new("4 hours", 4 * 60 * 60_000),
                SnoozeOption::new("24 hours", 24 * 60 * 60_000),
            ],
            list_picked: 1,
            table: table_state,
            table_rows,
            table_columns,
            gauges: [
                GaugeState::new(42.0, GaugeTone::Success),
                GaugeState::new(78.0, GaugeTone::Warning),
                GaugeState::new(95.0, GaugeTone::Danger),
            ],
            pager: {
                let mut pager = PagerState::new(25);
                pager.set_total(1000);
                pager.go_to(1);
                pager
            },
            color: ColorPickerState::new(Palette::default().accent),
            color_custom: false,
            scrubbers: sample_scrubbers(&MotionClock::new(now, false)),
        }
    }

    fn palette(&self) -> Palette {
        self.theme.palette(self.clock.now())
    }

    fn theme(&self) -> Theme {
        self.palette().to_theme()
    }

    fn style(&self, _theme: &Theme) -> theme::Style {
        let p = self.palette();
        theme::Style {
            background_color: p.base,
            text_color: p.text,
        }
    }

    fn animating(&self) -> bool {
        let now = self.clock.now();
        self.theme.is_animating(now)
            || self.tabs.is_animating(&self.clock)
            || self.toasts.is_animating(&self.clock)
            || !self.clock.reduced()
    }

    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            frames(self.animating()).map(Message::Frame),
            self.toasts.subscription().map(Message::Frame),
            iced::event::listen_with(key_pressed),
        ])
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Frame(now) => {
                self.clock.tick(now);
                self.toasts.tick(&self.clock);
            }
            Message::Theme(id) => self.theme.select(&id, self.clock.now()),
            Message::ReducedMotion(reduced) => {
                self.reduced = reduced;
                self.clock.set_reduced(reduced);
                self.theme.set_reduced_motion(reduced);
            }
            Message::Tab(index) => self.tabs.select(index, &self.clock),
            Message::Key(key) => {
                if modal::is_escape(&key) {
                    self.coords.close_help();
                    if let Some(dismissible) = self.modal {
                        if modal::allows_dismiss(dismissible, DismissSource::Escape) {
                            self.modal = None;
                        }
                    }
                } else if let Some(index) = self.tabs.navigate(&self.tab_items, &key) {
                    self.tabs.select(index, &self.clock);
                }
                match self.menu.nav().on_key(self.menu_hovered, &key) {
                    MenuKey::Move(index) => self.menu_hovered = Some(index),
                    MenuKey::Activate(index) => self.menu_picked = self.menu.action(index).copied(),
                    MenuKey::Dismiss => self.menu_hovered = None,
                    MenuKey::Ignored => {}
                }
            }
            Message::Menu(MenuMessage::Hover(index)) => self.menu_hovered = Some(index),
            Message::Menu(MenuMessage::Select(index)) => {
                self.menu_picked = self.menu.action(index).copied();
            }
            Message::ToggleDisclosure => self.disclosure_open = !self.disclosure_open,
            Message::Collapsible(toggle) => self.collapsible_open = toggle.open,
            Message::Switch(on) => self.collapsible_switch = on,
            Message::Checked(on) => self.checked = on,
            Message::CoordsChanged(value) => self.coords.set_text(value),
            Message::CoordsSubmit => {
                let error = parse_pair(&self.coords.text).err();
                self.coords.set_error(error);
            }
            Message::CoordsHelp(open) => self.coords.help_open = open,
            Message::OpenModal(dismissible) => self.modal = Some(dismissible),
            Message::CloseModal => self.modal = None,
            Message::Toast(kind) => {
                let message = "Sample notification body";
                let options = match kind {
                    ToastKind::Info => ToastOptions::info(message),
                    ToastKind::Success => ToastOptions::success(message),
                    ToastKind::Warning => ToastOptions::warning(message),
                    ToastKind::Error => ToastOptions::error(message),
                }
                .title(format!("{kind:?}"))
                .duration(Some(Duration::from_secs(6)));
                self.toasts.push(options, &self.clock);
            }
            Message::Toasts(message) => self.toasts.update(message, &self.clock),
            Message::Combo(message) => self.combo.update(message),
            Message::FocusMove(true) => return iced::widget::operation::focus_previous(),
            Message::FocusMove(false) => return iced::widget::operation::focus_next(),
            Message::FocusInput(value) => self.focus_input = value,
            Message::FocusPressed(label) => self.focus_pressed = Some(label),
            Message::SnoozeOpen(open) => self.snooze_open = open,
            Message::ActionDialog(state) => self.action_dialog = state,
            Message::Snooze(message) => self.snooze.update(message),
            Message::ListPicked(index) => self.list_picked = index,
            Message::Table(message) => {
                self.table
                    .update(message, &self.table_rows, &self.table_columns);
            }
            Message::Pager(page) => self.pager.go_to(page),
            Message::PagerSize(size) => self.pager.set_page_size(size),
            Message::PagerStatic => {}
            Message::ColorPicker(event) => match self.color.update(event) {
                Some(ColorPickerOutput::Changed(_)) => self.color_custom = true,
                Some(ColorPickerOutput::Reset) => {
                    self.color = ColorPickerState::new(self.palette().accent);
                    self.color_custom = false;
                }
                Some(ColorPickerOutput::Dragging(_)) | None => {}
            },
            Message::ColorSwatch => {}
            Message::ScrubDrag(i, ms) => self.scrubbers[i].1.drag_to(ms),
            Message::ScrubCommit => {}
            Message::ScrubStep(i, delta) => self.scrubbers[i].1.step(delta),
            Message::ScrubLive(i) => self.scrubbers[i].1.go_live(),
            Message::ScrubSpan(i, span) => self.scrubbers[i].1.set_span(span),
        }
        Task::none()
    }

    fn view(&self) -> Element<'_, Message> {
        let p = self.palette();
        let clock = &self.clock;
        let ghost = |label: &'static str, message: Message| {
            focus_button(p, text(label).size(13))
                .padding([6, 12])
                .on_press(message)
                .style(p.button(ButtonKind::Ghost))
        };

        let mut themes = row![text("Theme").size(13).color(p.text_secondary)]
            .spacing(8)
            .align_y(Alignment::Center);
        for spec in self.theme.registry().all() {
            themes = themes.push(
                focus_button(p, text(spec.name.clone()).size(13))
                    .padding([6, 12])
                    .on_press(Message::Theme(spec.id.clone()))
                    .style(p.button(if spec.id == self.theme.id() {
                        ButtonKind::Primary
                    } else {
                        ButtonKind::Ghost
                    })),
            );
        }
        themes = themes.push(space().width(Length::Fill)).push(
            toggler(self.reduced)
                .label("Reduced motion")
                .on_toggle(Message::ReducedMotion)
                .style(p.toggler()),
        );

        let badges = Tone::ALL.iter().fold(row![].spacing(8), |r, tone| {
            r.push(Badge::new(format!("{tone:?}")).tone(*tone).view(p))
        });
        let fixed_badges = Tone::ALL.iter().fold(column![].spacing(6), |c, tone| {
            c.push(
                row![
                    Badge::new(format!("{tone:?}"))
                        .tone(*tone)
                        .view_fixed(p, 88.0),
                    text("Description starts at the same x").size(12),
                ]
                .spacing(10),
            )
        });
        let title_section = Section::new("Section title", fixed_badges)
            .header(text("header slot").size(12).color(p.text_muted))
            .view(p);
        let exclusion_list = column![
            ExclusionList::new(
                vec![
                    ExclusionItem::new("curl.exe", r"C:\tools\curl.exe"),
                    ExclusionItem::new("Backup agent", ""),
                ],
                |_| Message::FocusPressed("Remove exclusion"),
            )
            .view(p),
            ExclusionList::new(Vec::new(), |_| Message::FocusPressed("Remove exclusion"))
                .empty_text("No apps are excluded")
                .editable(false)
                .view(p),
        ]
        .spacing(10);
        let glyphs = row![
            StatusGlyph::new(Tone::Success).label("Healthy").view(p),
            StatusGlyph::new(Tone::Warning).label("Degraded").view(p),
            StatusGlyph::new(Tone::Danger)
                .label("Failing")
                .pulse(clock)
                .view(p),
            StatusGlyph::new(Tone::Info).pulse(clock).view(p),
        ]
        .spacing(18)
        .align_y(Alignment::Center);
        let spinners = row![
            Spinner::new().size(SpinnerSize::Small).view(p, clock),
            Spinner::new().view(p, clock),
            Spinner::new().size(SpinnerSize::Large).view(p, clock),
        ]
        .spacing(16)
        .align_y(Alignment::Center);

        let intensity = self.theme.spec().effects.intensity;
        let stats = row![
            StatCard::new("CPU")
                .value("42")
                .unit("%")
                .detail("8 cores")
                .trend(TrendDirection::Up, Some("3% vs 1m".into()))
                .glow(true)
                .intensity(intensity)
                .view(p, clock),
            StatCard::new("Memory")
                .value("11.2")
                .unit("GiB")
                .tone(Tone::Warning)
                .detail("of 16 GiB")
                .intensity(intensity)
                .view(p, clock),
            StatCard::new("Packet loss")
                .value("0.4")
                .unit("%")
                .tone(Tone::Danger)
                .trend(TrendDirection::Down, None)
                .glow(true)
                .intensity(intensity)
                .view(p, clock),
            StatCard::new("Latency").loading(true).view(p, clock),
        ]
        .spacing(12);

        let gauge_states = &self.gauges;
        let gauge_cards = row![
            GaugeCard::new(gauge_states[0].view(clock, &p).label("CPU"))
                .title(Some("8 cores \u{b7} 16 threads"))
                .view(p),
            GaugeCard::new(gauge_states[1].view(clock, &p).label("Network"))
                .title(Some("A very long network adapter name that overflows"))
                .hint(Some("Link speed detected".into()))
                .view(p),
            GaugeCard::new(gauge_states[2].view(clock, &p).label("Disk")).view(p),
        ]
        .spacing(12);

        let tabs = Tabs::new(&self.tab_items, &self.tabs, Message::Tab).view(p, clock);
        let tab_body = text(format!(
            "Selected tab: {}",
            self.tab_items[self.tabs.selected()].label
        ))
        .size(13)
        .color(p.text_secondary);

        let combo = Combobox::new(&self.combo, "Pick a series")
            .view(p)
            .map(Message::Combo);
        let chosen = text(match self.combo.selected() {
            Some(value) => format!("Selected: {value}"),
            None => "Nothing selected".to_owned(),
        })
        .size(12)
        .color(p.text_muted);

        let now_ms = last_updated::now_ms();
        let freshness = row![
            LastUpdated::new(Some(now_ms.saturating_sub(4_000)), now_ms).view(p),
            LastUpdated::new(Some(now_ms.saturating_sub(95_000)), now_ms).view(p),
            LastUpdated::new(None, now_ms).view(p),
        ]
        .spacing(20);

        let actions = row![
            ghost("Open modal", Message::OpenModal(true)),
            ghost("Open locked modal", Message::OpenModal(false)),
            ghost("Open snooze dialog", Message::SnoozeOpen(true)),
            ghost("Action: confirm", Message::ActionDialog(Some(0))),
            ghost("Action: holders", Message::ActionDialog(Some(1))),
            ghost("Action: awaiting approval", Message::ActionDialog(Some(2))),
            ghost("Action: progress", Message::ActionDialog(Some(3))),
            ghost("Info toast", Message::Toast(ToastKind::Info)),
            ghost("Success toast", Message::Toast(ToastKind::Success)),
            ghost("Warning toast", Message::Toast(ToastKind::Warning)),
            ghost("Error toast", Message::Toast(ToastKind::Error)),
            Tooltip::new(
                ghost("Hover me", Message::Toast(ToastKind::Info)),
                "Delayed themed tooltip"
            )
            .view(p),
        ]
        .spacing(8);

        let context_menu = row![
            self.menu.view(p, self.menu_hovered).map(Message::Menu),
            text(match self.menu_picked {
                Some(action) =>
                    format!("Picked: {action}. Up, Down, Enter and Escape drive the menu."),
                None => "Hover or use Up, Down and Enter to pick an item.".to_owned(),
            })
            .size(12)
            .color(p.text_muted),
        ]
        .spacing(20);

        let keyboard_focus = column![
            row![
                form::action_button(
                    p,
                    "Save",
                    ButtonKind::Primary,
                    Some(Message::FocusPressed("Save"))
                ),
                form::input(
                    p,
                    "Type, then Tab on",
                    &self.focus_input,
                    Message::FocusInput
                )
                .width(220),
                form::action_button(p, "Disabled", ButtonKind::Ghost, None::<Message>),
                form::small_button(
                    p,
                    "Small",
                    ButtonKind::Ghost,
                    Some(Message::FocusPressed("Small"))
                ),
                form::chip(p, "Chip", false, Message::FocusPressed("Chip")),
                form::action_button(
                    p,
                    "Delete",
                    ButtonKind::Danger,
                    Some(Message::FocusPressed("Delete"))
                ),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            text(match self.focus_pressed {
                Some(label) => format!("Pressed: {label}"),
                None => "Tab and Shift+Tab move focus through buttons and inputs, skipping \
                         disabled ones. Enter or Space presses the focused button; a mouse click \
                         never shows the ring."
                    .to_owned(),
            })
            .size(12)
            .color(p.text_muted),
        ]
        .spacing(10)
        .into();

        let list = (0..3).fold(
            List::new().header(
                text("Bordered rows, one thin edge each")
                    .size(12)
                    .color(p.text_muted),
            ),
            |list, index| {
                list.push(
                    ListRow::new(text(format!("List row {}", index + 1)).size(13))
                        .selected(self.list_picked == index)
                        .on_press(Message::ListPicked(index))
                        .view(p),
                )
            },
        );
        let striped_table = container(table(
            &self.table,
            &self.table_rows,
            &self.table_columns,
            p,
            None,
            Message::Table,
        ))
        .height(220);

        let pagers = PAGER_STATIC_TOTALS.iter().fold(
            column![text(
                "Totals 0, 20, 25 and 26 shown with always_show, then 1,000 inside a frame"
            )
            .size(12)
            .color(p.text_muted)]
            .spacing(8),
            |pagers, total| {
                let mut state = PagerState::new(25);
                state.set_total(*total);
                pagers.push(
                    pager::view(&state, p)
                        .on_page(|_| Message::PagerStatic)
                        .always_show(true)
                        .bare(),
                )
            },
        );
        let pagers = pagers.push(
            container(
                pager::view(&self.pager, p)
                    .on_page(Message::Pager)
                    .on_page_size(Message::PagerSize)
                    .page_sizes(&PAGER_SIZES),
            )
            .style(p.table_frame()),
        );

        let offset = LocalOffset::current();
        let scrubbers = self.scrubbers.iter().enumerate().fold(
            column![].spacing(14),
            |col, (i, (title, state))| {
                col.push(
                    column![
                        text(*title).size(12).color(p.text_muted),
                        time_scrubber::view(state, &p, clock, offset)
                            .on_drag(move |ms| Message::ScrubDrag(i, ms))
                            .on_commit(Message::ScrubCommit)
                            .on_step(move |delta| Message::ScrubStep(i, delta))
                            .on_live(Message::ScrubLive(i))
                            .on_span(move |span| Message::ScrubSpan(i, span)),
                    ]
                    .spacing(6),
                )
            },
        );

        let color_picker: Element<'_, Message> = column![
            row![
                swatch_button(self.color.color(), false, Some(Message::ColorSwatch), p),
                swatch_button(self.color.color(), true, Some(Message::ColorSwatch), p),
                swatch_button::<Message>(self.color.color(), false, None, p),
            ]
            .spacing(8),
            ColorPicker::new(&self.color, Message::ColorPicker)
                .quick_picks([
                    ("Accent", p.accent),
                    ("Success", p.success),
                    ("Warning", p.warning),
                    ("Danger", p.danger),
                ])
                .reset(self.color_custom)
                .view(p),
        ]
        .spacing(10)
        .into();

        let page = column![
            themes,
            section(p, intensity, "Context menu", context_menu.into()),
            section(p, intensity, "Badge", badges.into()),
            section(p, intensity, "Section and fixed badge", title_section),
            section(p, intensity, "Exclusion list", exclusion_list.into()),
            section(
                p,
                intensity,
                "Checkbox",
                row![
                    checkbox::checkbox(&p, self.checked, Message::Checked),
                    checkbox::labelled(&p, "Unchecked", false, |_| Message::Checked(false)),
                    checkbox::disabled(&p, true, Some("Disabled checked".into())),
                    checkbox::disabled(&p, false, Some("Disabled".into())),
                ]
                .spacing(20)
                .into()
            ),
            section(p, intensity, "Status glyph", glyphs.into()),
            section(p, intensity, "Spinner", spinners.into()),
            stats,
            section(p, intensity, "Gauge card", gauge_cards.into()),
            section(
                p,
                intensity,
                "Tabs",
                column![tabs, tab_body].spacing(10).into()
            ),
            section(
                p,
                intensity,
                "Combobox",
                column![combo, chosen].spacing(6).width(320).into()
            ),
            Disclosure::new(
                "Disclosure",
                self.disclosure_open,
                Message::ToggleDisclosure,
                text("Hidden details revealed.")
                    .size(13)
                    .color(p.text_secondary),
            )
            .view(p),
            Collapsible::new(
                "gallery.collapsible",
                self.collapsible_open,
                row![
                    text("Collapsible").size(14).color(p.text),
                    toggler(self.collapsible_switch).on_toggle(Message::Switch),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
                text("Header switch does not toggle; the chevron does.")
                    .size(13)
                    .color(p.text_secondary),
            )
            .view(p, Message::Collapsible),
            section(
                p,
                intensity,
                "Coordinate field",
                self.coords.view(
                    p,
                    Message::CoordsChanged,
                    Message::CoordsSubmit,
                    Message::CoordsHelp(true),
                )
            ),
            section(
                p,
                intensity,
                "Skeleton",
                column![
                    Skeleton::text(3).view(p, clock),
                    Skeleton::chart(60.0).view(p, clock),
                    Skeleton::block(160, 20.0).view(p, clock),
                ]
                .spacing(10)
                .into()
            ),
            section(
                p,
                intensity,
                "Empty state",
                EmptyState::new("No data yet")
                    .description("Samples appear here once the agent reports.")
                    .action_button("Retry", ButtonKind::Ghost, Message::Toast(ToastKind::Info))
                    .view(p)
            ),
            section(p, intensity, "List and list row", list.view()),
            section(p, intensity, "Pager", pagers.into()),
            section(p, intensity, "Color picker", color_picker),
            section(p, intensity, "Time scrubber", scrubbers.into()),
            section(
                p,
                intensity,
                "Table: zebra rows, header background, outer border",
                striped_table.into()
            ),
            section(p, intensity, "Keyboard focus", keyboard_focus),
            section(p, intensity, "Last updated", freshness.into()),
            section(p, intensity, "Modal, toast, tooltip", actions.into()),
        ]
        .spacing(14)
        .padding(20);

        let base: Element<'_, Message> = container(scrollable(page).style(p.scrollable()))
            .width(Length::Fill)
            .height(Length::Fill)
            .into();

        let page: Element<'_, Message> = match self.modal {
            Some(dismissible) => Modal::new(
                base,
                modal::body(
                    p,
                    text("Escape, the scrim and the close button dismiss this dialog unless it is locked.")
                        .size(13)
                        .color(p.text_secondary),
                ),
                Message::CloseModal,
            )
            .size(ModalSize::Standard)
            .title(if dismissible { "Dismissible" } else { "Locked" })
            .dismissible(dismissible)
            .footer(form::action_button(
                p,
                "Done",
                ButtonKind::Primary,
                Some(Message::CloseModal),
            ))
            .view(p),
            None if self.action_dialog.is_some() => {
                action_dialog_view(base, p, clock, self.action_dialog.unwrap_or(0), &self.action_progress)
            }
            None if self.snooze_open => SnoozeDialog::new(
                base,
                &self.snooze,
                &self.snooze_presets,
                3,
                14,
                Message::Snooze,
                Message::SnoozeOpen(false),
                Message::SnoozeOpen(false),
            )
            .view(p),
            None if self.coords.help_open => {
                coordinate_field::help_modal(base, p, Message::CoordsHelp(false))
            }
            None => base,
        };

        iced::widget::stack![page, self.toasts.view(p, clock, 0.0).map(Message::Toasts)].into()
    }
}

fn table_id_cell<'a>(row: &'a (u32, &'static str)) -> Element<'a, Message> {
    text(row.0.to_string()).size(13).into()
}

fn table_name_cell<'a>(row: &'a (u32, &'static str)) -> Element<'a, Message> {
    text(row.1).size(13).into()
}

/// Series of `minutes` one-minute buckets ending at `end_ms`, shaped by `shape(index)`.
fn scrub_series(end_ms: i64, minutes: usize, shape: impl Fn(usize) -> (f32, u32)) -> ScrubSeries {
    ScrubSeries {
        bucket_ms: STEP_MS,
        start_unix_ms: end_ms - minutes as i64 * STEP_MS,
        buckets: (0..minutes)
            .map(|i| {
                let (bytes, entries) = shape(i);
                ScrubBucket {
                    bytes: Some(bytes),
                    entries,
                }
            })
            .collect(),
    }
}

fn sample_scrubbers(clock: &MotionClock) -> Vec<(&'static str, ScrubberState)> {
    let now = last_updated::now_ms() as i64;
    let wave = |i: usize| {
        let x = i as f32 / 9.0;
        (
            (x.sin() + 1.2) * 4.0e6 + (i % 7) as f32 * 3.0e5,
            ((x * 0.7).cos().abs() * 40.0) as u32,
        )
    };
    let build = |span: ScrubSpan, floor_ms: i64, series: Option<ScrubSeries>| {
        let mut state = ScrubberState::new(span);
        state.set_bounds(now - floor_ms, now);
        state.set_series(series, clock);
        state
    };
    let day = 24 * 60 * STEP_MS;
    let mut past = build(
        ScrubSpan::SixHours,
        7 * day,
        Some(scrub_series(now, 360, wave)),
    );
    past.drag_to(now - 95 * STEP_MS);
    vec![
        (
            "Live, 1 h, with a series",
            build(ScrubSpan::Hour, 7 * day, Some(scrub_series(now, 60, wave))),
        ),
        ("Historical, 6 h, with a series", past),
        ("24 h, no series yet", build(ScrubSpan::Day, 7 * day, None)),
        (
            "7 d, flat series",
            build(
                ScrubSpan::Week,
                7 * day,
                Some(scrub_series(now, 7 * 24 * 60, |_| (1.0e6, 3))),
            ),
        ),
        (
            "Two hours of history: longer spans disabled",
            build(
                ScrubSpan::Hour,
                120 * STEP_MS,
                Some(scrub_series(now, 60, wave)),
            ),
        ),
    ]
}

fn sample_menu() -> ContextMenu<&'static str> {
    ContextMenu::new()
        .header("CPU 12%  Memory 41%\nDown 1.2 MiB/s  Up 220 KiB/s")
        .item(MenuItem::new("Open Arcane Uplink", "show").icon(Icon::LayoutDashboard))
        .item(MenuItem::new("Events (3 unread)", "events").icon(Icon::Bell))
        .item(
            MenuItem::new("Show widgets", "widgets")
                .icon(Icon::LayoutGrid)
                .enabled(false)
                .hint("No widgets yet"),
        )
        .separator()
        .item(MenuItem::new("Always on top", "on-top").checked(true))
        .item(MenuItem::new("Click-through", "click-through").checked(false))
        .item(MenuItem::new("Refresh now", "refresh").shortcut_hint("F5"))
        .separator()
        .item(MenuItem::new("Quit", "quit").icon(Icon::X).danger(true))
}

fn section<'a>(
    p: Palette,
    intensity: f32,
    title: &'static str,
    body: Element<'a, Message>,
) -> Element<'a, Message> {
    Panel::new(body).title(title).intensity(intensity).view(p)
}

fn key_pressed(
    event: iced::Event,
    status: iced::event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    match event {
        iced::Event::Keyboard(keyboard::Event::KeyPressed {
            key: keyboard::Key::Named(keyboard::key::Named::Tab),
            modifiers,
            ..
        }) if status == iced::event::Status::Ignored => Some(Message::FocusMove(modifiers.shift())),
        iced::Event::Keyboard(keyboard::Event::KeyPressed { key, .. }) => Some(Message::Key(key)),
        _ => None,
    }
}

fn sample_progress() -> ProgressPanel {
    let mut panel = ProgressPanel::new();
    panel.progress = uplink_proto::actions::JobProgress {
        items_done: 120,
        items_total: None,
        bytes_done: 48_000_000,
        current: Some(
            r"C:\Users\me\AppData\Local\Temp\cache\a-very-long-folder-name\file.tmp".into(),
        ),
    };
    panel
}

/// The sample dialogs of the entity action flow, one per state.
fn action_dialog_view<'a>(
    base: Element<'a, Message>,
    p: Palette,
    clock: &MotionClock,
    state: u8,
    progress: &'a ProgressPanel,
) -> Element<'a, Message> {
    use uplink_proto::actions::{
        HolderKind, HolderPolicy, LockHolder, ProcessStart, ProcessTarget,
    };

    let close = Message::ActionDialog(None);
    let holder = |name: &str, policy| LockHolder {
        process: ProcessTarget {
            pid: 100,
            start: ProcessStart::EpochSeconds(1),
            name: name.into(),
            exe_path: None,
        },
        user: Some("me".into()),
        services: Vec::new(),
        kind: HolderKind::OpenFile,
        paths: vec![r"C:\Temp\report.xlsx".into(), r"C:\Temp\notes.txt".into()],
        policy,
    };
    let (title, body, footer): (&str, Element<'a, Message>, Element<'a, Message>) = match state {
        0 => {
            let mut dialog = ConfirmDialog::new("Delete report.xlsx?", "Delete permanently");
            dialog
                .lines
                .push(r"C:\Temp\report.xlsx will be deleted".into());
            dialog.irreversible =
                Some("Deleted items don't go to the Recycle Bin and can't be recovered".into());
            dialog.warning = Some("This folder holds files of a program you have open".into());
            dialog.approval = Approval::UacConsent;
            dialog.acks = AckState::default();
            let body = dialog.body(p, |_, _| Message::ActionDialog(Some(0)));
            let footer = dialog.footer(p, close.clone(), close.clone());
            ("Delete report.xlsx?", body, footer)
        }
        1 => {
            let mut picker = HolderPicker::new(
                vec![
                    holder("excel.exe", HolderPolicy::Allowed),
                    holder(
                        "explorer.exe",
                        HolderPolicy::Warn {
                            reason: "Ending it closes your taskbar".into(),
                        },
                    ),
                    holder(
                        "csrss.exe",
                        HolderPolicy::Denied {
                            reason: "Windows needs this program".into(),
                        },
                    ),
                ],
                vec!["Folders a program is only browsing are not detected on Windows.".into()],
            );
            picker.restart_offered = true;
            let body = picker.body(
                p,
                |_, _| Message::ActionDialog(Some(1)),
                |_, _| Message::ActionDialog(Some(1)),
                |_| Message::ActionDialog(Some(1)),
            );
            let footer = form::action_button(p, "Cancel", ButtonKind::Ghost, Some(close.clone()));
            ("Programs using these items", body, footer)
        }
        2 => (
            "report.xlsx",
            awaiting_approval_body(p, clock),
            space().into(),
        ),
        _ => (
            "Deleting cache",
            progress.body(p, clock, std::time::Duration::from_secs(7)),
            ProgressPanel::footer(p, Some(close.clone()), false),
        ),
    };
    Modal::new(base, modal::body(p, body), close)
        .title(title)
        .footer(footer)
        .size(ModalSize::Standard)
        .view(p)
}
