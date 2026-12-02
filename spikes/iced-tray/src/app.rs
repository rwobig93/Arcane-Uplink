//! `iced::daemon` that owns the tray and reacts to tray, menu and notification events.

use std::time::Duration;

use iced::widget::{button, column, text};
use iced::window::{self, Mode};
use iced::{Element, Subscription, Task};

use crate::bridge::{ids, Bridge, BridgeEvent};
use crate::notify;
use crate::tray::Tray;

#[derive(Debug, Clone)]
pub enum Message {
    Bridge(BridgeEvent),
    WindowOpened(window::Id),
    WindowClosed(window::Id),
    Step,
    BumpCount,
    ShowToast,
}

/// Scripted run that injects events through the same channel the OS callbacks use, so the loop
/// plumbing can be verified without a human clicking the tray.
const SELF_TEST_STEPS: u32 = 14;

pub struct State {
    window: Option<window::Id>,
    tray: Option<Tray>,
    count: u32,
    log: Vec<String>,
    self_test: Option<u32>,
}

impl State {
    pub fn run(self_test: bool) -> iced::Result {
        iced::daemon(move || Self::boot(self_test), Self::update, Self::view)
            .title(|_: &Self, _| "iced tray spike".to_owned())
            .subscription(Self::subscription)
            .run()
    }

    fn boot(self_test: bool) -> (Self, Task<Message>) {
        let (id, open) = window::open(window::Settings::default());
        let state = Self {
            window: Some(id),
            tray: None,
            count: 0,
            log: Vec::new(),
            self_test: self_test.then_some(0),
        };
        (state, open.map(Message::WindowOpened))
    }

    fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            Bridge::subscription().map(Message::Bridge),
            window::close_events().map(Message::WindowClosed),
        ];
        if self.self_test.is_some() && self.tray.is_some() {
            subs.push(iced::time::every(Duration::from_millis(700)).map(|_| Message::Step));
        }
        Subscription::batch(subs)
    }

    fn record(&mut self, line: impl Into<String>) {
        let line = line.into();
        println!("{line}");
        self.log.push(line);
        if self.log.len() > 12 {
            self.log.remove(0);
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::WindowOpened(id) => {
                self.window = Some(id);
                self.record(format!("window opened {id:?}"));
                if self.tray.is_none() {
                    match Tray::create(self.count) {
                        Ok(tray) => {
                            self.tray = Some(tray);
                            self.record("tray created after first window event");
                        }
                        Err(e) => self.record(format!("tray creation failed: {e}")),
                    }
                }
                Task::none()
            }
            Message::WindowClosed(id) => {
                if self.window == Some(id) {
                    self.window = None;
                }
                self.record(format!("window closed {id:?}; process alive (daemon)"));
                Task::none()
            }
            Message::Bridge(event) => self.on_bridge(event),
            Message::BumpCount => {
                self.set_count(self.count + 1);
                Task::none()
            }
            Message::ShowToast => {
                self.show_toast();
                Task::none()
            }
            Message::Step => self.step(),
        }
    }

    fn on_bridge(&mut self, event: BridgeEvent) -> Task<Message> {
        self.record(format!("bridge event: {event:?}"));
        match event {
            BridgeEvent::TrayLeftClick
            | BridgeEvent::TrayDoubleClick
            | BridgeEvent::NotificationActivated(_) => self.show_and_focus(),
            BridgeEvent::NotificationDismissed => Task::none(),
            BridgeEvent::Menu(id) => match id.as_str() {
                ids::SHOW | ids::WIDGETS | ids::QUICK_STATS => self.show_and_focus(),
                ids::HIDE => match self.window {
                    Some(id) => window::set_mode(id, Mode::Hidden),
                    None => Task::none(),
                },
                ids::CLOSE_WINDOW => match self.window {
                    Some(id) => window::close(id),
                    None => Task::none(),
                },
                ids::COUNT_UP => {
                    self.set_count(self.count + 1);
                    Task::none()
                }
                ids::COUNT_RESET => {
                    self.set_count(0);
                    Task::none()
                }
                ids::TEST_TOAST => {
                    self.show_toast();
                    Task::none()
                }
                ids::QUIT => iced::exit(),
                _ => Task::none(),
            },
        }
    }

    /// Reopens the window when it was closed, otherwise unhides and focuses it.
    fn show_and_focus(&mut self) -> Task<Message> {
        match self.window {
            Some(id) => Task::batch([window::set_mode(id, Mode::Windowed), window::gain_focus(id)]),
            None => {
                let (id, open) = window::open(window::Settings::default());
                self.window = Some(id);
                open.map(Message::WindowOpened)
            }
        }
    }

    fn set_count(&mut self, count: u32) {
        self.count = count;
        let result = match &self.tray {
            Some(tray) => tray.set_count(count),
            None => Err("no tray".to_owned()),
        };
        match result {
            Ok(()) => self.record(format!("badge updated to {count}")),
            Err(e) => self.record(format!("badge update failed: {e}")),
        }
    }

    fn show_toast(&mut self) {
        match notify::show("Arcane Uplink", "Spike notification - click to focus") {
            Ok(()) => self.record("toast shown"),
            Err(e) => self.record(format!("toast failed: {e}")),
        }
    }

    fn step(&mut self) -> Task<Message> {
        let Some(step) = self.self_test else {
            return Task::none();
        };
        self.self_test = Some(step + 1);
        self.record(format!("self-test step {step}"));
        let menu = |id: &str| Bridge::send(BridgeEvent::Menu(id.to_owned()));
        match step {
            0 => self.set_count(1),
            1 => self.set_count(9),
            2 => self.set_count(10),
            3 => self.set_count(0),
            4 => Bridge::send(BridgeEvent::TrayLeftClick),
            5 => menu(ids::HIDE),
            6 => menu(ids::SHOW),
            7 => menu(ids::CLOSE_WINDOW),
            8 => Bridge::send(BridgeEvent::TrayLeftClick),
            9 => menu(ids::TEST_TOAST),
            10 => menu(ids::CLOSE_WINDOW),
            11 => Bridge::send(BridgeEvent::NotificationActivated(Some(
                "selftest".to_owned(),
            ))),
            12 => menu(ids::WIDGETS),
            s if s >= SELF_TEST_STEPS => return iced::exit(),
            _ => {}
        }
        Task::none()
    }

    fn view(&self, _window: window::Id) -> Element<'_, Message> {
        let mut col = column![
            text(format!("unread: {}", self.count)),
            button("Unread +1").on_press(Message::BumpCount),
            button("Test toast").on_press(Message::ShowToast),
        ]
        .spacing(8)
        .padding(16);
        for line in &self.log {
            col = col.push(text(line.clone()).size(12));
        }
        col.into()
    }
}
