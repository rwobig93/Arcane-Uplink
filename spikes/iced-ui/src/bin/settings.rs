use std::time::Instant;

use iced::widget::{
    button, column, container, mouse_area, opaque, pick_list, row, scrollable, slider, space,
    stack, text, text_input, toggler,
};
use iced::{theme, window, Alignment, Element, Length, Subscription, Theme};
use iced_ui_spike::anim::{Tween, TRANSITION};
use iced_ui_spike::palette::{NeonPalette, Preset};
use iced_ui_spike::style::ButtonKind;
use iced_ui_spike::switcher::ThemeState;

const TAB_W: f32 = 118.0;
const TAB_H: f32 = 36.0;

pub fn main() -> iced::Result {
    iced::application(App::new, App::update, App::view)
        .title("Arcane Uplink - Settings")
        .subscription(App::subscription)
        .theme(App::theme)
        .style(App::style)
        .antialiasing(true)
        .window_size((980.0, 640.0))
        .run()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    General,
    Data,
    Network,
    Agent,
    Startup,
    Updates,
}

impl Tab {
    const ALL: [Tab; 6] = [
        Tab::General,
        Tab::Data,
        Tab::Network,
        Tab::Agent,
        Tab::Startup,
        Tab::Updates,
    ];

    fn label(self) -> &'static str {
        match self {
            Tab::General => "General",
            Tab::Data => "Data",
            Tab::Network => "Network",
            Tab::Agent => "Agent",
            Tab::Startup => "Startup & tray",
            Tab::Updates => "Updates",
        }
    }

    fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RateUnit {
    Bits,
    Bytes,
}

impl std::fmt::Display for RateUnit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            RateUnit::Bits => "Bits per second",
            RateUnit::Bytes => "Bytes per second",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Channel {
    Stable,
    Beta,
    Nightly,
}

impl std::fmt::Display for Channel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Channel::Stable => "Stable",
            Channel::Beta => "Beta",
            Channel::Nightly => "Nightly",
        })
    }
}

#[derive(Debug, Clone)]
enum Message {
    Frame(Instant),
    Tab(Tab),
    Theme(Preset),
    Retention(f32),
    SampleMs(String),
    Rate(RateUnit),
    LinkSpeed(f32),
    LiveView(bool),
    ApiEnabled(bool),
    ApiPort(String),
    RotateToken,
    Autostart(bool),
    CloseToTray(bool),
    AskClear,
    ConfirmClear,
    CancelClear,
    AutoUpdate(bool),
    Channel(Channel),
    CheckUpdates,
}

struct App {
    theme: ThemeState,
    tab: Tab,
    tab_pos: Tween,
    reveal: Tween,
    now: Instant,
    retention_days: f32,
    sample_ms: String,
    rate: RateUnit,
    link_mbps: f32,
    live_view: bool,
    api_enabled: bool,
    api_port: String,
    token: String,
    token_rev: u32,
    autostart: bool,
    close_to_tray: bool,
    confirm_clear: bool,
    status: String,
    auto_update: bool,
    channel: Channel,
}

impl App {
    fn new() -> Self {
        Self {
            theme: ThemeState::new(Preset::Magenta),
            tab: Tab::General,
            tab_pos: Tween::new(0.0, TRANSITION),
            reveal: Tween::new(1.0, TRANSITION),
            now: Instant::now(),
            retention_days: 30.0,
            sample_ms: "1000".into(),
            rate: RateUnit::Bits,
            link_mbps: 1000.0,
            live_view: true,
            api_enabled: true,
            api_port: "47821".into(),
            token: Self::token_for(0),
            token_rev: 0,
            autostart: true,
            close_to_tray: true,
            confirm_clear: false,
            status: String::new(),
            auto_update: true,
            channel: Channel::Stable,
        }
    }

    fn token_for(rev: u32) -> String {
        format!(
            "au_{:08x}{:08x}",
            rev.wrapping_mul(0x9e37_79b1),
            rev ^ 0xa5a5_5a5a
        )
    }

    fn update(&mut self, message: Message) {
        match message {
            Message::Frame(now) => self.now = now,
            Message::Tab(tab) => {
                self.now = Instant::now();
                if tab != self.tab {
                    self.tab = tab;
                    self.tab_pos.set(tab.index() as f32, self.now);
                    self.reveal.restart(0.0, 1.0, self.now);
                }
            }
            Message::Theme(preset) => {
                self.now = Instant::now();
                self.theme.select(preset, self.now);
            }
            Message::Retention(v) => self.retention_days = v.round(),
            Message::SampleMs(s) => {
                if s.len() <= 5 && s.chars().all(|c| c.is_ascii_digit()) {
                    self.sample_ms = s;
                }
            }
            Message::Rate(r) => self.rate = r,
            Message::LinkSpeed(v) => self.link_mbps = (v / 100.0).round() * 100.0,
            Message::LiveView(v) => self.live_view = v,
            Message::ApiEnabled(v) => self.api_enabled = v,
            Message::ApiPort(s) => {
                if s.len() <= 5 && s.chars().all(|c| c.is_ascii_digit()) {
                    self.api_port = s;
                }
            }
            Message::RotateToken => {
                self.token_rev += 1;
                self.token = Self::token_for(self.token_rev);
                self.status = "Token rotated".into();
            }
            Message::Autostart(v) => self.autostart = v,
            Message::CloseToTray(v) => self.close_to_tray = v,
            Message::AskClear => self.confirm_clear = true,
            Message::CancelClear => self.confirm_clear = false,
            Message::ConfirmClear => {
                self.confirm_clear = false;
                self.status = "Cache cleared".into();
            }
            Message::AutoUpdate(v) => self.auto_update = v,
            Message::Channel(c) => self.channel = c,
            Message::CheckUpdates => self.status = "You are on the latest version".into(),
        }
    }

    fn subscription(&self) -> Subscription<Message> {
        let now = self.now;
        let animating = self.theme.is_animating(now)
            || self.tab_pos.is_animating(now)
            || self.reveal.is_animating(now);
        if animating {
            window::frames().map(Message::Frame)
        } else {
            Subscription::none()
        }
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
        let header = row![
            text("Settings").size(28).color(p.text),
            space().width(Length::Fill),
            self.theme.view(self.now, Message::Theme),
        ]
        .align_y(Alignment::Center);

        let reveal = self.reveal.value(self.now);
        let body = scrollable(container(self.tab_body(p)).padding(iced::Padding {
            top: (1.0 - reveal) * 14.0,
            right: 12.0,
            bottom: 0.0,
            left: 0.0,
        }))
        .height(Length::Fill);

        let status = text(self.status.clone()).size(13).color(p.success);
        let page = container(column![header, self.tabs(p), body, status].spacing(18))
            .padding(24)
            .width(Length::Fill)
            .height(Length::Fill);

        if self.confirm_clear {
            stack![page, self.modal(p)].into()
        } else {
            page.into()
        }
    }

    fn tabs(&self, p: NeonPalette) -> Element<'_, Message> {
        let pos = self.tab_pos.value(self.now);
        let indicator = row![
            space().width(pos * TAB_W),
            container(space())
                .width(TAB_W)
                .height(TAB_H)
                .style(p.selection()),
        ];
        let mut tabs = row![];
        for tab in Tab::ALL {
            let weight = (1.0 - (pos - tab.index() as f32).abs()).clamp(0.0, 1.0);
            tabs = tabs.push(
                button(
                    text(tab.label())
                        .size(14)
                        .width(Length::Fill)
                        .align_x(Alignment::Center)
                        .color(iced_ui_spike::palette::lerp_color(
                            p.text_dim, p.accent, weight,
                        )),
                )
                .width(TAB_W)
                .height(TAB_H)
                .padding([0, 4])
                .on_press(Message::Tab(tab))
                .style(p.nav_item(0.0)),
            );
        }
        stack![indicator, tabs].into()
    }

    fn card<'a>(
        &self,
        p: NeonPalette,
        title: &'a str,
        rows: Vec<Element<'a, Message>>,
    ) -> Element<'a, Message> {
        let mut body = column![text(title).size(17).color(p.accent)].spacing(14);
        for r in rows {
            body = body.push(r);
        }
        container(body)
            .padding(18)
            .width(Length::Fill)
            .style(p.panel())
            .into()
    }

    fn field<'a>(
        &self,
        p: NeonPalette,
        label: &'a str,
        hint: &'a str,
        control: Element<'a, Message>,
    ) -> Element<'a, Message> {
        row![
            column![
                text(label).size(15).color(p.text),
                text(hint).size(12).color(p.text_dim)
            ]
            .spacing(2)
            .width(Length::Fill),
            container(control).width(260).align_x(Alignment::End),
        ]
        .align_y(Alignment::Center)
        .into()
    }

    fn tab_body(&self, p: NeonPalette) -> Element<'_, Message> {
        let toggle = |label: &'static str, on: bool, msg: fn(bool) -> Message| {
            toggler(on).label(label).on_toggle(msg).style(p.toggler())
        };
        let input = |value: &str, msg: fn(String) -> Message| {
            text_input("", value).on_input(msg).style(p.text_input())
        };

        let cards: Vec<Element<'_, Message>> = match self.tab {
            Tab::General => vec![self.card(
                p,
                "Appearance",
                vec![self.field(
                    p,
                    "Accent preset",
                    "Applies to every window",
                    self.theme.view(self.now, Message::Theme),
                )],
            )],
            Tab::Data => vec![self.card(
                p,
                "Data retention & sampling",
                vec![
                    self.field(
                        p,
                        "Retention",
                        "Days of history kept on disk",
                        row![
                            slider(1.0..=365.0, self.retention_days, Message::Retention)
                                .style(p.slider()),
                            text(format!("{:.0} d", self.retention_days))
                                .size(14)
                                .width(48)
                                .color(p.accent),
                        ]
                        .spacing(10)
                        .align_y(Alignment::Center)
                        .into(),
                    ),
                    self.field(
                        p,
                        "Sampling interval",
                        "Milliseconds between samples",
                        input(&self.sample_ms, Message::SampleMs).into(),
                    ),
                ],
            )],
            Tab::Network => vec![
                self.card(
                    p,
                    "Network live view",
                    vec![toggle("Show live traffic map", self.live_view, Message::LiveView).into()],
                ),
                self.card(
                    p,
                    "Rate unit and link speed",
                    vec![
                        self.field(
                            p,
                            "Rate unit",
                            "How throughput is displayed",
                            pick_list(
                                [RateUnit::Bits, RateUnit::Bytes],
                                Some(self.rate),
                                Message::Rate,
                            )
                            .style(p.pick_list())
                            .menu_style(p.menu())
                            .width(Length::Fill)
                            .into(),
                        ),
                        self.field(
                            p,
                            "Link speed",
                            "Used to scale the gauges",
                            row![
                                slider(100.0..=10000.0, self.link_mbps, Message::LinkSpeed)
                                    .style(p.slider()),
                                text(format!("{:.0} Mb", self.link_mbps))
                                    .size(14)
                                    .width(64)
                                    .color(p.accent),
                            ]
                            .spacing(10)
                            .align_y(Alignment::Center)
                            .into(),
                        ),
                    ],
                ),
            ],
            Tab::Agent => vec![self.card(
                p,
                "Local REST API",
                vec![
                    toggle("Enable local API", self.api_enabled, Message::ApiEnabled).into(),
                    self.field(
                        p,
                        "Port",
                        "Loopback only",
                        input(&self.api_port, Message::ApiPort).into(),
                    ),
                    self.field(
                        p,
                        "Bearer token",
                        "Shown once per rotation",
                        row![
                            text(&self.token).size(13).color(p.accent2),
                            button(text("Rotate token").size(13))
                                .padding([6, 12])
                                .on_press(Message::RotateToken)
                                .style(p.button(ButtonKind::Primary)),
                        ]
                        .spacing(12)
                        .align_y(Alignment::Center)
                        .into(),
                    ),
                ],
            )],
            Tab::Startup => vec![
                self.card(
                    p,
                    "Startup and tray",
                    vec![
                        toggle("Launch at login", self.autostart, Message::Autostart).into(),
                        toggle("Close to tray", self.close_to_tray, Message::CloseToTray).into(),
                    ],
                ),
                self.card(
                    p,
                    "Cache",
                    vec![self.field(
                        p,
                        "Clear cache",
                        "Removes cached geo and probe data",
                        button(text("Clear cache").size(13))
                            .padding([6, 12])
                            .on_press(Message::AskClear)
                            .style(p.button(ButtonKind::Danger))
                            .into(),
                    )],
                ),
            ],
            Tab::Updates => vec![self.card(
                p,
                "Updates",
                vec![
                    toggle("Check automatically", self.auto_update, Message::AutoUpdate).into(),
                    self.field(
                        p,
                        "Channel",
                        "Release stream to follow",
                        pick_list(
                            [Channel::Stable, Channel::Beta, Channel::Nightly],
                            Some(self.channel),
                            Message::Channel,
                        )
                        .style(p.pick_list())
                        .menu_style(p.menu())
                        .width(Length::Fill)
                        .into(),
                    ),
                    button(text("Check now").size(13))
                        .padding([6, 12])
                        .on_press(Message::CheckUpdates)
                        .style(p.button(ButtonKind::Ghost))
                        .into(),
                ],
            )],
        };

        let mut col = column![].spacing(16);
        for c in cards {
            col = col.push(c);
        }
        col.into()
    }

    fn modal(&self, p: NeonPalette) -> Element<'_, Message> {
        let dialog = container(
            column![
                text("Clear cache?").size(20).color(p.text),
                text("Cached geo and probe data will be removed and rebuilt on demand.")
                    .size(14)
                    .color(p.text_dim),
                row![
                    button(text("Cancel").size(13))
                        .padding([6, 14])
                        .on_press(Message::CancelClear)
                        .style(p.button(ButtonKind::Ghost)),
                    button(text("Clear").size(13))
                        .padding([6, 14])
                        .on_press(Message::ConfirmClear)
                        .style(p.button(ButtonKind::Danger)),
                ]
                .spacing(10),
            ]
            .spacing(14),
        )
        .padding(24)
        .max_width(420)
        .style(p.modal());

        opaque(
            mouse_area(container(dialog).center(Length::Fill).style(p.scrim()))
                .on_press(Message::CancelClear),
        )
    }
}
