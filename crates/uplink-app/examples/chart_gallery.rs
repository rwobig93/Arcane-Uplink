//! Chart-family gallery with live mock data.
//!
//! `cargo run -p uplink-app --example chart_gallery`. Every component eases on new data;
//! "Reduce motion" snaps instead, and unticking "Live data" stops all timers so the frame counter
//! shows the app going fully idle once motion settles. Drag across or wheel over the history
//! chart to pick a custom window. Frames come from `motion::frames`, which caps the rate on the
//! software renderer. `-- --paused` starts with live data off and
//! `-- --reduced` starts with reduced motion.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use iced::widget::{button, checkbox, column, container, row, scrollable, text, Column, Row};
use iced::{time, window, Alignment, Element, Length, Subscription, Task, Theme};
use uplink_app::kit::bar::BarState;
use uplink_app::kit::chart::{
    ChartData, ChartId, ChartKind, ChartState, HoverSync, Series, Tone, TooltipOrder, ValueFormat,
    YAxis,
};
use uplink_app::kit::gauge::GaugeState;
use uplink_app::kit::heatgrid::HeatGridState;
use uplink_app::kit::range_picker::{RangePicker, TimeRangePreset};
use uplink_app::kit::sparkline::{SparkRange, SparklineState};
use uplink_app::motion::{self, Animate, MotionClock};
use uplink_app::theme::{ButtonKind, Palette, ThemeRegistry, ThemeRuntime, DEFAULT_THEME_ID};
use uplink_core::time::now_unix_ms;
use uplink_proto::query::TimeRange;

const LIVE_POINTS: usize = 300;
const CORES: usize = 16;
const SPARK_BASE: [f32; 3] = [40.0, 12.0, 25.0];
const HISTORY_WIDTH_PX: f32 = 900.0;
const LINKED_POINTS: i64 = 60;
const LINKED_LINE: ChartId = ChartId(1);
const LINKED_STACK: ChartId = ChartId(2);

fn main() -> iced::Result {
    iced::application(Gallery::new, Gallery::update, Gallery::view)
        .title("Arcane Uplink - Chart gallery")
        .subscription(Gallery::subscription)
        .theme(Gallery::theme)
        .antialiasing(true)
        .window(window::Settings {
            size: iced::Size::new(1180.0, 900.0),
            ..Default::default()
        })
        .run()
}

/// Small deterministic xorshift generator for mock data.
struct Rng(u64);

impl Rng {
    fn unit(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }

    fn walk(&mut self, from: f32, step: f32, lo: f32, hi: f32) -> f32 {
        (from + (self.unit() - 0.5) * 2.0 * step).clamp(lo, hi)
    }
}

#[derive(Debug, Clone)]
enum Message {
    Frame(Instant),
    Tick,
    Shuffle,
    Preset(TimeRangePreset),
    Selected(TimeRange),
    ToggleLive(usize),
    ToggleHistory(usize),
    ToggleStacked(usize),
    Reduced(bool),
    Live(bool),
    Theme(String),
    LinkedHover(ChartId, Option<i64>),
}

struct Gallery {
    theme: ThemeRuntime,
    clock: MotionClock,
    live: bool,
    frames: u64,
    rng: Rng,
    preset: Option<TimeRangePreset>,
    live_xs: VecDeque<i64>,
    live_cpu: VecDeque<Option<f32>>,
    live_mem: VecDeque<Option<f32>>,
    live_chart: ChartState,
    history: ChartState,
    stacked: ChartState,
    linked_line: ChartState,
    linked_stack: ChartState,
    linked: HoverSync,
    gauges: Vec<(String, GaugeState)>,
    bars: Vec<BarState>,
    sparks: Vec<(String, Tone, SparklineState)>,
    heat: HeatGridState,
    cores: Vec<f32>,
}

impl Gallery {
    fn new() -> Self {
        let now = Instant::now();
        let reduced = std::env::args().any(|a| a == "--reduced");
        let clock = MotionClock::new(now, reduced);
        let mut gallery = Self {
            theme: ThemeRuntime::new(ThemeRegistry::builtin(), DEFAULT_THEME_ID, now),
            clock,
            live: !std::env::args().any(|a| a == "--paused"),
            frames: 0,
            rng: Rng(0x9e37_79b9_7f4a_7c15),
            preset: Some(TimeRangePreset::OneHour),
            live_xs: VecDeque::new(),
            live_cpu: VecDeque::new(),
            live_mem: VecDeque::new(),
            live_chart: ChartState::new(ChartKind::Line)
                .with_y_axis(YAxis::Fixed {
                    min: 0.0,
                    max: 100.0,
                })
                .with_value_format(ValueFormat::new(|v| format!("{v:.0}%"))),
            history: ChartState::new(ChartKind::Area)
                .with_y_axis(YAxis::AutoFromZero)
                .with_value_format(ValueFormat::new(|v| format!("{v:.1} MB/s"))),
            stacked: ChartState::new(ChartKind::StackedBar),
            linked_line: ChartState::new(ChartKind::Line)
                .with_y_axis(YAxis::AutoFromZero)
                .with_value_format(ValueFormat::new(|v| format!("{v:.0}%"))),
            linked_stack: ChartState::new(ChartKind::StackedBar)
                .with_value_format(ValueFormat::new(|v| format!("{v:.0}%")))
                .with_tooltip_order(TooltipOrder::ValueDesc)
                .with_tooltip_total("Total"),
            linked: HoverSync::new(),
            gauges: ["CPU", "Memory", "Disk"]
                .into_iter()
                .map(|l| (l.to_owned(), GaugeState::new(0.0, Tone::Success)))
                .collect(),
            bars: (0..7).map(|_| BarState::new(0.0, Tone::Success)).collect(),
            sparks: [
                ("Download", Tone::Accent),
                ("Upload", Tone::Accent2),
                ("Latency", Tone::Warning),
            ]
            .into_iter()
            .map(|(l, t)| {
                (
                    l.to_owned(),
                    t,
                    SparklineState::new(60, SparkRange::AutoFromZero),
                )
            })
            .collect(),
            heat: HeatGridState::new(),
            cores: vec![30.0; CORES],
        };
        gallery.theme.set_reduced_motion(reduced);
        gallery.seed_live();
        gallery.seed_sparks();
        gallery.seed_linked();
        gallery.tick_heat();
        gallery.load_history(TimeRangePreset::OneHour.window_ending_at(now_unix_ms()));
        gallery.shuffle();
        gallery
    }

    fn palette(&self) -> Palette {
        self.theme.palette(self.clock.now())
    }

    fn theme(&self) -> Theme {
        self.theme.iced_theme(self.clock.now())
    }

    fn animating(&self) -> bool {
        let mut items: Vec<&dyn Animate> =
            vec![&self.live_chart, &self.history, &self.stacked, &self.heat];
        items.extend(self.gauges.iter().map(|(_, g)| g as &dyn Animate));
        items.extend(self.bars.iter().map(|b| b as &dyn Animate));
        items.extend(self.sparks.iter().map(|(_, _, s)| s as &dyn Animate));
        self.clock.any_active(items) || self.theme.is_animating(self.clock.now())
    }

    fn seed_live(&mut self) {
        let end = now_unix_ms() / 1_000 * 1_000;
        let (mut cpu, mut mem) = (35.0, 55.0);
        for i in 0..LIVE_POINTS {
            cpu = self.rng.walk(cpu, 6.0, 0.0, 100.0);
            mem = self.rng.walk(mem, 1.5, 0.0, 100.0);
            self.live_xs
                .push_back(end - (LIVE_POINTS - 1 - i) as i64 * 1_000);
            let gap = (120..126).contains(&i);
            self.live_cpu.push_back((!gap).then_some(cpu));
            self.live_mem.push_back(Some(mem));
        }
        self.push_live_chart();
    }

    fn push_live_chart(&mut self) {
        let data = ChartData::new(self.live_xs.iter().copied().collect())
            .with_series(Series::new("CPU", self.live_cpu.iter().copied().collect()))
            .with_series(Series::new(
                "Memory",
                self.live_mem.iter().copied().collect(),
            ));
        let end = self.live_xs.back().copied().unwrap_or_default() + 1_000;
        self.live_chart.set_data(data, &self.clock);
        self.live_chart.set_window(
            Some(TimeRangePreset::FiveMinutes.window_ending_at(end)),
            &self.clock,
        );
    }

    fn tick_live(&mut self) {
        let last_cpu = self
            .live_cpu
            .iter()
            .rev()
            .flatten()
            .next()
            .copied()
            .unwrap_or(40.0);
        let last_mem = self.live_mem.back().copied().flatten().unwrap_or(50.0);
        let next_x = self.live_xs.back().copied().unwrap_or_else(now_unix_ms) + 1_000;
        let cpu = self.rng.walk(last_cpu, 18.0, 0.0, 100.0);
        let mem = self.rng.walk(last_mem, 4.0, 0.0, 100.0);
        self.live_xs.push_back(next_x);
        self.live_cpu
            .push_back((self.rng.unit() > 0.04).then_some(cpu));
        self.live_mem.push_back(Some(mem));
        while self.live_xs.len() > LIVE_POINTS {
            self.live_xs.pop_front();
            self.live_cpu.pop_front();
            self.live_mem.pop_front();
        }
        self.push_live_chart();

        for (i, (_, _, spark)) in self.sparks.iter_mut().enumerate() {
            let v = SPARK_BASE[i] * (0.4 + 1.2 * self.rng.unit());
            spark.push((self.rng.unit() > 0.03).then_some(v), &self.clock);
        }
        self.tick_heat();
    }

    fn seed_sparks(&mut self) {
        for (i, (_, _, spark)) in self.sparks.iter_mut().enumerate() {
            let history: Vec<Option<f32>> = (0..61)
                .map(|_| Some(SPARK_BASE[i] * (0.4 + 1.2 * self.rng.unit())))
                .collect();
            spark.replace(&history, &self.clock);
        }
    }

    fn seed_linked(&mut self) {
        let end = now_unix_ms() / 1_000 * 1_000;
        let xs: Vec<i64> = (0..LINKED_POINTS)
            .map(|i| end - (LINKED_POINTS - 1 - i) * 10_000)
            .collect();
        let apps = ["Browser", "Editor", "Build", "Sync"];
        let columns: Vec<Vec<f32>> = apps
            .iter()
            .map(|_| {
                let mut v = 5.0 + self.rng.unit() * 25.0;
                (0..LINKED_POINTS)
                    .map(|_| {
                        v = self.rng.walk(v, 6.0, 0.0, 40.0);
                        v
                    })
                    .collect()
            })
            .collect();
        let mut line = ChartData::new(xs.clone());
        let mut stack = ChartData::new(xs);
        for (app, values) in apps.iter().zip(&columns) {
            let values: Vec<Option<f32>> = values.iter().copied().map(Some).collect();
            stack = stack.with_series(Series::new(*app, values));
        }
        let totals: Vec<Option<f32>> = (0..LINKED_POINTS as usize)
            .map(|i| Some(columns.iter().map(|c| c[i]).sum::<f32>()))
            .collect();
        line = line.with_series(Series::new("Total", totals));
        let other: Vec<Option<f32>> = (0..LINKED_POINTS)
            .map(|_| Some(self.rng.unit() * 60.0))
            .collect();
        stack = stack.with_series(Series::new("Other", other).pinned_last());
        self.linked_line.set_data(line, &self.clock);
        self.linked_stack.set_data(stack, &self.clock);
    }

    fn tick_heat(&mut self) {
        for core in &mut self.cores {
            *core = self.rng.walk(*core, 25.0, 0.0, 100.0);
        }
        let unknown = (self.rng.unit() * 40.0) as usize;
        let loads: Vec<Option<f32>> = self
            .cores
            .iter()
            .enumerate()
            .map(|(i, v)| (i != unknown).then_some(*v))
            .collect();
        self.heat.set(&loads, &self.clock);
    }

    fn load_history(&mut self, window: TimeRange) {
        let preset = self.preset.unwrap_or(TimeRangePreset::OneHour);
        let points = preset
            .point_count(HISTORY_WIDTH_PX, &Default::default())
            .clamp(2, 600) as i64;
        let step = (window.duration_ms() / points).max(1);
        let xs: Vec<i64> = (0..points)
            .map(|i| window.start_unix_ms + i * step)
            .collect();
        let (mut rx, mut tx) = (20.0 + self.rng.unit() * 60.0, 5.0 + self.rng.unit() * 15.0);
        let gap_at = (self.rng.unit() * points as f32 * 0.8) as i64;
        let mut rx_values = Vec::new();
        let mut tx_values = Vec::new();
        for i in 0..points {
            rx = self.rng.walk(rx, 8.0, 0.0, 120.0);
            tx = self.rng.walk(tx, 3.0, 0.0, 40.0);
            let gap = (gap_at..gap_at + points / 25).contains(&i);
            rx_values.push((!gap).then_some(rx));
            tx_values.push((!gap).then_some(tx));
        }
        let data = ChartData::new(xs)
            .with_series(Series::new("Download", rx_values))
            .with_series(Series::new("Upload", tx_values));
        self.history.set_window(Some(window), &self.clock);
        self.history.set_data(data, &self.clock);
    }

    fn shuffle(&mut self) {
        for (_, gauge) in &mut self.gauges {
            let v = self.rng.unit() * 100.0;
            gauge.set(v, Tone::for_threshold(v, 60.0, 85.0), &self.clock);
        }
        for bar in &mut self.bars {
            let v = self.rng.unit();
            bar.set(v, Tone::for_threshold(v, 0.6, 0.85), &self.clock);
        }
        let day = 86_400_000;
        let end = now_unix_ms() / day * day;
        let xs: Vec<i64> = (0..14).map(|i| end - (13 - i) * day).collect();
        let mut series = |label: &str, scale: f32| {
            let values = (0..14)
                .map(|_| Some((self.rng.unit() * scale).round()))
                .collect();
            Series::new(label, values)
        };
        let data = ChartData::new(xs)
            .with_series(series("Installed", 12.0))
            .with_series(series("Updated", 20.0))
            .with_series(series("Removed", 6.0));
        self.stacked.set_window(
            Some(TimeRange::new(end - 14 * day + day / 2, end + day / 2)),
            &self.clock,
        );
        self.stacked.set_data(data, &self.clock);
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Frame(now) => {
                self.frames += 1;
                self.clock.tick(now);
                return Task::none();
            }
            _ => self.clock.tick(Instant::now()),
        }
        match message {
            Message::Frame(_) => {}
            Message::Tick => self.tick_live(),
            Message::Shuffle => self.shuffle(),
            Message::Preset(preset) => {
                self.preset = Some(preset);
                self.load_history(preset.window_ending_at(now_unix_ms()));
            }
            Message::Selected(range) => {
                self.preset = None;
                self.load_history(range);
            }
            Message::ToggleLive(i) => self.live_chart.toggle_series(i, &self.clock),
            Message::ToggleHistory(i) => self.history.toggle_series(i, &self.clock),
            Message::ToggleStacked(i) => self.stacked.toggle_series(i, &self.clock),
            Message::Reduced(reduced) => {
                self.clock.set_reduced(reduced);
                self.theme.set_reduced_motion(reduced);
            }
            Message::Live(live) => self.live = live,
            Message::Theme(id) => self.theme.select(&id, self.clock.now()),
            Message::LinkedHover(chart, ts) => {
                if self.linked.update(chart, ts) {
                    self.linked_line
                        .set_guide(self.linked.guide_for(LINKED_LINE));
                    self.linked_stack
                        .set_guide(self.linked.guide_for(LINKED_STACK));
                }
            }
        }
        Task::none()
    }

    fn subscription(&self) -> Subscription<Message> {
        let active = self.animating();
        let frames = motion::frames(active).map(Message::Frame);
        let timers = if self.live {
            Subscription::batch([
                time::every(Duration::from_secs(1)).map(|_| Message::Tick),
                time::every(Duration::from_secs(3)).map(|_| Message::Shuffle),
            ])
        } else {
            Subscription::none()
        };
        Subscription::batch([frames, timers])
    }

    fn panel<'a>(
        &self,
        title: &'a str,
        body: impl Into<Element<'a, Message>>,
    ) -> Element<'a, Message> {
        let p = self.palette();
        container(column![text(title).size(14).color(p.text_secondary), body.into()].spacing(10))
            .padding(14)
            .width(Length::Fill)
            .style(p.panel())
            .into()
    }

    fn view(&self) -> Element<'_, Message> {
        let p = self.palette();
        let clock = &self.clock;

        let themes = Row::with_children(self.theme.registry().all().map(|spec| {
            let kind = if spec.id == self.theme.id() {
                ButtonKind::Primary
            } else {
                ButtonKind::Ghost
            };
            button(text(spec.name.clone()).size(12))
                .padding([3, 10])
                .style(p.button(kind))
                .on_press(Message::Theme(spec.id.clone()))
                .into()
        }))
        .spacing(4);
        let status = text(format!(
            "frames drawn: {}   {}",
            self.frames,
            if self.animating() {
                "animating"
            } else {
                "idle"
            },
        ))
        .size(12)
        .color(p.text_muted);
        let controls = row![
            checkbox(clock.reduced())
                .label("Reduce motion")
                .on_toggle(Message::Reduced),
            checkbox(self.live)
                .label("Live data")
                .on_toggle(Message::Live),
            themes,
        ]
        .spacing(18)
        .align_y(Alignment::Center);

        let live = column![
            self.live_chart.view(clock, &p).height(200),
            self.live_chart.legend(p, Message::ToggleLive),
        ]
        .spacing(6);

        let history = column![
            RangePicker::new(TimeRangePreset::ALL, self.preset, p, Message::Preset),
            self.history
                .view(clock, &p)
                .height(220)
                .on_select(Message::Selected),
            self.history.legend(p, Message::ToggleHistory),
        ]
        .spacing(8);

        let stacked = column![
            self.stacked.view(clock, &p).height(180),
            self.stacked.legend(p, Message::ToggleStacked),
        ]
        .spacing(6);

        let linked = column![
            self.linked_line
                .view(clock, &p)
                .height(120)
                .wheel_zoom(false)
                .on_hover(|ts| Message::LinkedHover(LINKED_LINE, ts)),
            self.linked_stack
                .view(clock, &p)
                .height(160)
                .wheel_zoom(false)
                .on_hover(|ts| Message::LinkedHover(LINKED_STACK, ts)),
        ]
        .spacing(6);

        let gauges = Row::with_children(
            self.gauges
                .iter()
                .map(|(label, g)| g.view(clock, &p).size(120.0).label(label.as_str()).into()),
        )
        .spacing(18);

        let horizontal = Column::with_children(
            self.bars[..3]
                .iter()
                .map(|b| b.view(clock, &p).thickness(8.0).into()),
        )
        .spacing(12)
        .width(Length::Fill);
        let vertical = Row::with_children(self.bars[3..].iter().map(|b| {
            b.view(clock, &p)
                .vertical()
                .thickness(12.0)
                .length(120)
                .into()
        }))
        .spacing(10);
        let bars = row![horizontal, vertical]
            .spacing(24)
            .align_y(Alignment::Center);

        let sparks = Column::with_children(self.sparks.iter().map(|(label, tone, spark)| {
            row![
                text(label.as_str())
                    .size(12)
                    .color(p.text_secondary)
                    .width(80),
                spark.view(clock, tone.color(&p)).height(30),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .into()
        }))
        .spacing(8);

        let content = column![
            row![text("Chart gallery").size(20).color(p.text), status]
                .spacing(18)
                .align_y(Alignment::Center),
            controls,
            self.panel(
                "Live CPU and memory (line, 5 min sliding window, gaps)",
                live
            ),
            self.panel(
                "History (area, presets, drag to brush, wheel to zoom)",
                history
            ),
            row![
                self.panel("Install activity (stacked bars)", stacked),
                self.panel("Gauges", gauges),
            ]
            .spacing(14),
            self.panel(
                "Linked charts (hover one, the other follows; stacked tooltip sorts by value with Other last and a total)",
                linked
            ),
            row![self.panel("Bars", bars), self.panel("Sparklines", sparks),].spacing(14),
            self.panel(
                "Per-core load (heat grid)",
                self.heat.view(clock, &p).columns(8)
            ),
        ]
        .spacing(14)
        .padding(18);

        container(scrollable(content))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| container::Style {
                background: Some(p.base.into()),
                text_color: Some(p.text),
                ..Default::default()
            })
            .into()
    }
}
