use std::time::{Duration, Instant};

use iced::widget::{button, canvas, column, container, mouse_area, row, space, text};
use iced::{theme, time, window, Alignment, Color, Element, Length, Subscription, Task, Theme};
use iced_ui_spike::anim::Tween;
use iced_ui_spike::mock::{MockMetrics, Walk};
use iced_ui_spike::palette::{NeonPalette, Preset};
use iced_ui_spike::style::ButtonKind;
use iced_ui_spike::switcher::ThemeState;
use iced_ui_spike::widgets::{live_dot, Tile};

const EASE: Duration = Duration::from_millis(650);

pub fn main() -> iced::Result {
    iced::application(App::new, App::update, App::view)
        .title("Arcane Uplink - Widget")
        .subscription(App::subscription)
        .theme(App::theme)
        .style(App::style)
        .antialiasing(true)
        .window(window::Settings {
            size: iced::Size::new(360.0, 480.0),
            resizable: false,
            decorations: false,
            transparent: true,
            ..Default::default()
        })
        .run()
}

#[derive(Debug, Clone, Copy)]
enum Group {
    Cpu,
    Memory,
    Gpu,
    Network,
    Disk,
}

impl Group {
    /// One accent per metric family, matching `tileGroupChartColor` in the React app.
    fn color(self, p: &NeonPalette) -> Color {
        match self {
            Group::Cpu => p.accent,
            Group::Memory => p.accent2,
            Group::Gpu => p.success,
            Group::Network => p.text,
            Group::Disk => p.warning,
        }
    }
}

/// Tile layout of the full widget: `FULL_DEFAULT_TILE_IDS` plus a disk tile.
struct TileSpec {
    label: &'static str,
    group: Group,
    walk: fn(&MockMetrics) -> &Walk,
    format: fn(f32) -> String,
}

fn percent(v: f32) -> String {
    format!("{v:.0}%")
}

fn celsius(v: f32) -> String {
    format!("{v:.0} C")
}

fn rate(v: f32) -> String {
    format!("{v:.1} MB/s")
}

const SPECS: [TileSpec; 9] = [
    TileSpec {
        label: "GPU VRAM",
        group: Group::Gpu,
        walk: |m| &m.vram,
        format: percent,
    },
    TileSpec {
        label: "GPU Temp",
        group: Group::Gpu,
        walk: |m| &m.gpu_temp,
        format: celsius,
    },
    TileSpec {
        label: "GPU",
        group: Group::Gpu,
        walk: |m| &m.gpu,
        format: percent,
    },
    TileSpec {
        label: "CPU Temp",
        group: Group::Cpu,
        walk: |m| &m.cpu_temp,
        format: celsius,
    },
    TileSpec {
        label: "CPU (16c)",
        group: Group::Cpu,
        walk: |m| &m.cpu,
        format: percent,
    },
    TileSpec {
        label: "Memory",
        group: Group::Memory,
        walk: |m| &m.memory,
        format: percent,
    },
    TileSpec {
        label: "Network In",
        group: Group::Network,
        walk: |m| &m.net_down,
        format: rate,
    },
    TileSpec {
        label: "Network Out",
        group: Group::Network,
        walk: |m| &m.net_up,
        format: rate,
    },
    TileSpec {
        label: "C: (I/O)",
        group: Group::Disk,
        walk: |m| &m.disk,
        format: percent,
    },
];

#[derive(Debug, Clone)]
enum Message {
    Frame(Instant),
    Pulse(Instant),
    Sample,
    Theme(Preset),
    Drag,
    TogglePin,
    Close,
}

struct App {
    theme: ThemeState,
    metrics: MockMetrics,
    caches: Vec<canvas::Cache>,
    /// Displayed (eased) value per tile.
    shown: Vec<Tween>,
    slide: Tween,
    pinned: bool,
    now: Instant,
    origin: Instant,
}

impl App {
    fn new() -> Self {
        let metrics = MockMetrics::new(42);
        let shown = SPECS
            .iter()
            .map(|s| Tween::new((s.walk)(&metrics).value, EASE))
            .collect();
        let now = Instant::now();
        Self {
            theme: ThemeState::new(Preset::Lime),
            metrics,
            caches: SPECS.iter().map(|_| canvas::Cache::default()).collect(),
            shown,
            slide: Tween::new(1.0, EASE),
            pinned: false,
            now,
            origin: now,
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        if !matches!(message, Message::Pulse(_)) {
            self.caches.iter().for_each(canvas::Cache::clear);
        }
        match message {
            Message::Frame(now) | Message::Pulse(now) => self.now = now,
            Message::Sample => {
                self.now = Instant::now();
                self.metrics.tick();
                for (tween, spec) in self.shown.iter_mut().zip(&SPECS) {
                    tween.set((spec.walk)(&self.metrics).value, self.now);
                }
                self.slide.restart(0.0, 1.0, self.now);
            }
            Message::Theme(preset) => {
                self.now = Instant::now();
                self.theme.select(preset, self.now);
            }
            Message::Drag => return window::latest().and_then(window::drag),
            Message::TogglePin => {
                self.pinned = !self.pinned;
                let level = if self.pinned {
                    window::Level::AlwaysOnBottom
                } else {
                    window::Level::Normal
                };
                return window::latest().and_then(move |id| window::set_level(id, level));
            }
            Message::Close => return iced::exit(),
        }
        Task::none()
    }

    // Frames run only while a value is easing or the palette is cross-fading; the 15 Hz pulse
    // tick covers the live dot in between and the 1 Hz tick produces new samples.
    fn subscription(&self) -> Subscription<Message> {
        let now = self.now;
        let easing = self.theme.is_animating(now)
            || self.slide.is_animating(now)
            || self.shown.iter().any(|t| t.is_animating(now));
        let driver = if easing {
            window::frames().map(Message::Frame)
        } else {
            time::every(Duration::from_millis(66)).map(Message::Pulse)
        };
        Subscription::batch([
            driver,
            time::every(Duration::from_secs(1)).map(|_| Message::Sample),
        ])
    }

    fn palette(&self) -> NeonPalette {
        self.theme.palette(self.now)
    }

    fn theme(&self) -> Theme {
        self.palette().to_theme()
    }

    fn style(&self, _theme: &Theme) -> theme::Style {
        theme::Style {
            background_color: Color::TRANSPARENT,
            text_color: self.palette().text,
        }
    }

    fn view(&self) -> Element<'_, Message> {
        let p = self.palette();
        let slide = self.slide.value(self.now);

        let title = mouse_area(
            row![
                live_dot(p, self.now, self.origin),
                text("Arcane Uplink").size(15).color(p.text),
                space().width(Length::Fill),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .on_press(Message::Drag);
        let pin_label = if self.pinned { "Unpin" } else { "Pin" };
        let bar = row![
            title,
            button(text(pin_label).size(12))
                .padding([2, 8])
                .on_press(Message::TogglePin)
                .style(p.button(ButtonKind::Ghost)),
            button(text("x").size(12))
                .padding([2, 8])
                .on_press(Message::Close)
                .style(p.button(ButtonKind::Danger)),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let mut tiles = column![].spacing(9);
        for ((spec, shown), cache) in SPECS.iter().zip(&self.shown).zip(&self.caches) {
            let walk = (spec.walk)(&self.metrics);
            let value = shown.value(self.now);
            tiles = tiles.push(
                Tile {
                    label: spec.label.to_owned(),
                    value: (spec.format)(value),
                    fraction: (value - walk.min) / (walk.max - walk.min),
                    color: spec.group.color(&p),
                    data: &walk.history,
                    range: (walk.min, walk.max),
                    slide,
                    spark_height: 28.0,
                    compact: true,
                    cache: Some(cache),
                }
                .view(p),
            );
        }

        container(
            column![
                bar,
                tiles,
                space().height(Length::Fill),
                self.theme.view(self.now, Message::Theme)
            ]
            .spacing(12),
        )
        .padding(14)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(p.shell())
        .into()
    }
}
