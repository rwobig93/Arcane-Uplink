use std::time::{Duration, Instant};

use iced::widget::{button, canvas, column, container, mouse_area, row, space, stack, text};
use iced::{theme, time, window, Alignment, Element, Length, Subscription, Theme};
use iced_ui_spike::anim::{Tween, TRANSITION};
use iced_ui_spike::mock::{MockMetrics, Walk};
use iced_ui_spike::palette::{lerp_color, NeonPalette, Preset};
use iced_ui_spike::style::ButtonKind;
use iced_ui_spike::switcher::ThemeState;
use iced_ui_spike::widgets::{live_dot, Tile};

const ITEM_H: f32 = 40.0;
const ITEM_GAP: f32 = 4.0;

pub fn main() -> iced::Result {
    iced::application(App::new, App::update, App::view)
        .title("Arcane Uplink")
        .subscription(App::subscription)
        .theme(App::theme)
        .style(App::style)
        .antialiasing(true)
        .window_size((1100.0, 700.0))
        .run()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Overview,
    Resources,
    Installs,
    Network,
    Reachability,
    Alerts,
    Widgets,
    Settings,
    About,
}

impl Section {
    const ALL: [Section; 9] = [
        Section::Overview,
        Section::Resources,
        Section::Installs,
        Section::Network,
        Section::Reachability,
        Section::Alerts,
        Section::Widgets,
        Section::Settings,
        Section::About,
    ];

    fn label(self) -> &'static str {
        match self {
            Section::Overview => "Overview",
            Section::Resources => "Resources",
            Section::Installs => "Installs",
            Section::Network => "Network",
            Section::Reachability => "Reachability",
            Section::Alerts => "Alerts",
            Section::Widgets => "Widgets",
            Section::Settings => "Settings",
            Section::About => "About",
        }
    }

    fn index(self) -> usize {
        Self::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }

    fn blurb(self) -> &'static str {
        match self {
            Section::Overview => "Live system health at a glance",
            Section::Resources => "CPU, memory, GPU and disk over time",
            Section::Installs => "Tracked installs and their footprint",
            Section::Network => "Throughput, latency and connections",
            Section::Reachability => "Probe targets and path health",
            Section::Alerts => "Rules, history and notification channels",
            Section::Widgets => "Desktop widgets and their layouts",
            Section::Settings => "Appearance, startup, agent and updates",
            Section::About => "Version, licences and diagnostics",
        }
    }

    fn live(self) -> bool {
        matches!(
            self,
            Section::Overview | Section::Resources | Section::Network
        )
    }
}

#[derive(Debug, Clone)]
enum Message {
    Frame(Instant),
    Pulse(Instant),
    Sample,
    Select(Section),
    Hover(Section, bool),
    Theme(Preset),
}

struct App {
    theme: ThemeState,
    section: Section,
    indicator: Tween,
    reveal: Tween,
    hover: Vec<Tween>,
    metrics: MockMetrics,
    caches: Vec<canvas::Cache>,
    now: Instant,
    origin: Instant,
}

impl App {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            theme: ThemeState::new(Preset::Cyan),
            section: Section::Overview,
            indicator: Tween::new(0.0, TRANSITION),
            reveal: Tween::new(1.0, TRANSITION),
            hover: Section::ALL
                .iter()
                .map(|_| Tween::new(0.0, Duration::from_millis(160)))
                .collect(),
            metrics: MockMetrics::new(7),
            caches: (0..6).map(|_| canvas::Cache::default()).collect(),
            now,
            origin: now,
        }
    }

    fn update(&mut self, message: Message) {
        if !matches!(message, Message::Pulse(_)) {
            self.caches.iter().for_each(canvas::Cache::clear);
        }
        match message {
            Message::Frame(now) | Message::Pulse(now) => self.now = now,
            Message::Sample => self.metrics.tick(),
            Message::Select(section) => {
                self.now = Instant::now();
                if section != self.section {
                    self.section = section;
                    self.indicator.set(section.index() as f32, self.now);
                    self.reveal.restart(0.0, 1.0, self.now);
                }
            }
            Message::Hover(section, on) => {
                self.now = Instant::now();
                self.hover[section.index()].set(f32::from(on), self.now);
            }
            Message::Theme(preset) => {
                self.now = Instant::now();
                self.theme.select(preset, self.now);
            }
        }
    }

    fn animating(&self) -> bool {
        let now = self.now;
        self.theme.is_animating(now)
            || self.indicator.is_animating(now)
            || self.reveal.is_animating(now)
            || self.hover.iter().any(|h| h.is_animating(now))
    }

    // Frames only while something is mid-transition; the pulse and data ticks are slower and
    // only run on live sections, so an idle static section schedules no redraws at all.
    fn subscription(&self) -> Subscription<Message> {
        let mut subs = Vec::new();
        if self.animating() {
            subs.push(window::frames().map(Message::Frame));
        } else if self.section.live() {
            subs.push(time::every(Duration::from_millis(66)).map(Message::Pulse));
        }
        if self.section.live() {
            subs.push(time::every(Duration::from_secs(1)).map(|_| Message::Sample));
        }
        Subscription::batch(subs)
    }

    fn palette(&self) -> NeonPalette {
        self.theme.palette(self.now)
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

    fn view(&self) -> Element<'_, Message> {
        let p = self.palette();
        row![self.sidebar(p), self.content(p)].into()
    }

    fn sidebar(&self, p: NeonPalette) -> Element<'_, Message> {
        let pos = self.indicator.value(self.now);
        let indicator = column![
            space().height(pos * (ITEM_H + ITEM_GAP)),
            container(space())
                .width(Length::Fill)
                .height(ITEM_H)
                .style(p.selection()),
        ];

        let mut items = column![].spacing(ITEM_GAP);
        for section in Section::ALL {
            let i = section.index();
            let weight = (1.0 - (pos - i as f32).abs()).clamp(0.0, 1.0);
            let label = text(section.label())
                .size(15)
                .color(lerp_color(p.text, p.accent, weight));
            items = items.push(
                mouse_area(
                    button(label)
                        .width(Length::Fill)
                        .height(ITEM_H)
                        .padding([0, 14])
                        .on_press(Message::Select(section))
                        .style(p.nav_item(self.hover[i].value(self.now) * (1.0 - weight))),
                )
                .on_enter(Message::Hover(section, true))
                .on_exit(Message::Hover(section, false)),
            );
        }

        let brand = row![
            live_dot(p, self.now, self.origin),
            text("Arcane Uplink").size(19).color(p.text)
        ]
        .spacing(10)
        .align_y(Alignment::Center);

        container(
            column![brand, stack![indicator, items]]
                .spacing(24)
                .padding(16),
        )
        .width(230)
        .height(Length::Fill)
        .style(p.sidebar())
        .into()
    }

    fn content(&self, p: NeonPalette) -> Element<'_, Message> {
        let reveal = self.reveal.value(self.now);
        let header = row![
            column![
                text(self.section.label()).size(28).color(p.text),
                text(self.section.blurb()).size(14).color(p.text_dim),
            ]
            .spacing(2),
            space().width(Length::Fill),
            self.theme.view(self.now, Message::Theme),
        ]
        .align_y(Alignment::Center);

        container(
            column![header, self.cards(p)]
                .spacing(22)
                .padding(iced::Padding {
                    top: 24.0 + (1.0 - reveal) * 16.0,
                    right: 28.0,
                    bottom: 24.0,
                    left: 28.0,
                }),
        )
        .width(Length::Fill)
        .into()
    }

    fn cards(&self, p: NeonPalette) -> Element<'_, Message> {
        let m = &self.metrics;
        let pct = |w: &Walk| format!("{:.0}%", w.value);
        let tiles: Vec<Tile<'_>> = match self.section {
            Section::Overview => vec![
                self.tile("CPU", pct(&m.cpu), &m.cpu, p.accent),
                self.tile("Memory", pct(&m.memory), &m.memory, p.accent2),
                self.tile("GPU", pct(&m.gpu), &m.gpu, p.success),
                self.tile("Disk busy", pct(&m.disk), &m.disk, p.warning),
                self.tile(
                    "Net down",
                    format!("{:.1} MB/s", m.net_down.value),
                    &m.net_down,
                    p.accent,
                ),
                self.tile(
                    "Latency",
                    format!("{:.0} ms", m.latency.value),
                    &m.latency,
                    p.danger,
                ),
            ],
            Section::Resources => vec![
                self.tile("CPU", pct(&m.cpu), &m.cpu, p.accent),
                self.tile(
                    "CPU temp",
                    format!("{:.0} C", m.cpu_temp.value),
                    &m.cpu_temp,
                    p.danger,
                ),
                self.tile("Memory", pct(&m.memory), &m.memory, p.accent2),
                self.tile("GPU VRAM", pct(&m.vram), &m.vram, p.success),
            ],
            Section::Network => vec![
                self.tile(
                    "Down",
                    format!("{:.1} MB/s", m.net_down.value),
                    &m.net_down,
                    p.accent,
                ),
                self.tile(
                    "Up",
                    format!("{:.1} MB/s", m.net_up.value),
                    &m.net_up,
                    p.accent2,
                ),
                self.tile(
                    "Latency",
                    format!("{:.0} ms", m.latency.value),
                    &m.latency,
                    p.warning,
                ),
            ],
            _ => Vec::new(),
        };

        let cells: Vec<Element<'_, Message>> = if tiles.is_empty() {
            (1..=4).map(|n| self.placeholder(p, n)).collect()
        } else {
            tiles
                .into_iter()
                .enumerate()
                .map(|(i, mut t)| {
                    t.cache = self.caches.get(i);
                    container(t.view(p)).padding(16).style(p.panel()).into()
                })
                .collect()
        };

        let mut grid = column![].spacing(16);
        let mut cells = cells.into_iter().peekable();
        while cells.peek().is_some() {
            let mut line = row![].spacing(16);
            for cell in cells.by_ref().take(3) {
                line = line.push(container(cell).width(Length::FillPortion(1)));
            }
            grid = grid.push(line);
        }
        grid.into()
    }

    fn tile<'a>(
        &'a self,
        label: &str,
        value: String,
        walk: &'a Walk,
        color: iced::Color,
    ) -> Tile<'a> {
        Tile {
            label: label.to_owned(),
            value,
            fraction: walk.fraction(),
            color,
            data: &walk.history,
            range: (walk.min, walk.max),
            slide: 1.0,
            spark_height: 46.0,
            compact: false,
            cache: None,
        }
    }

    fn placeholder(&self, p: NeonPalette, n: usize) -> Element<'_, Message> {
        container(
            column![
                text(format!("{} card {n}", self.section.label()))
                    .size(16)
                    .color(p.text),
                text("Placeholder content for this section")
                    .size(13)
                    .color(p.text_dim),
                space().height(Length::Fill),
                button(text("Open").size(13))
                    .padding([6, 14])
                    .style(p.button(ButtonKind::Ghost)),
            ]
            .spacing(6),
        )
        .padding(16)
        .height(130)
        .width(Length::Fill)
        .style(p.panel())
        .into()
    }
}
