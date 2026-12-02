//! Reports the adapter and surface alpha mode iced selects, then exits (or stays open when
//! `PROBE_STAY` is set so idle CPU can be sampled from outside).

use std::time::{Duration, Instant};

use iced::widget::{column, container, progress_bar, text};
use iced::{system, theme, window, Element, Length, Subscription, Task, Theme};
use iced_glass_spike::{colors, LogCapture};

pub fn main() -> iced::Result {
    LogCapture::install();
    iced::application(Probe::new, Probe::update, Probe::view)
        .title("Probe spike")
        .subscription(Probe::subscription)
        .theme(|_: &Probe| Theme::Dark)
        .style(|_: &Probe, _| theme::Style {
            background_color: colors::BASE,
            text_color: colors::TEXT,
        })
        .window(window::Settings {
            transparent: std::env::var_os("PROBE_OPAQUE").is_none(),
            size: (640.0, 360.0).into(),
            ..window::Settings::default()
        })
        .run()
}

#[derive(Debug, Clone)]
enum Message {
    Info(Box<system::Information>),
    Done,
    Frame(Instant),
}

struct Probe {
    info: Option<system::Information>,
    started: Instant,
    phase: f32,
    frames: u32,
    last_report: Instant,
}

impl Probe {
    fn new() -> (Self, Task<Message>) {
        (
            Self {
                info: None,
                started: Instant::now(),
                phase: 0.0,
                frames: 0,
                last_report: Instant::now(),
            },
            Task::future(settle())
                .then(|_| system::information().map(|i| Message::Info(Box::new(i)))),
        )
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Info(info) => {
                println!("backend: {}", info.graphics_backend);
                println!("adapter: {}", info.graphics_adapter);
                println!(
                    "adapter is cpu (device_type Cpu): {}",
                    LogCapture::adapter_is_cpu()
                );
                println!("alpha non-opaque: {:?}", LogCapture::alpha_non_opaque());
                for line in LogCapture::alpha_lines() {
                    println!("{line}");
                }
                self.info = Some(*info);
                if std::env::var_os("PROBE_STAY").is_some() {
                    Task::none()
                } else {
                    Task::future(settle()).map(|_| Message::Done)
                }
            }
            Message::Done => iced::exit(),
            Message::Frame(now) => {
                self.phase = (now - self.started).as_secs_f32().fract();
                self.frames += 1;
                if now - self.last_report >= Duration::from_secs(5) {
                    println!("frames per second: {:.1}", self.frames as f32 / 5.0);
                    self.frames = 0;
                    self.last_report = now;
                }
                Task::none()
            }
        }
    }

    /// Continuous frames only when `PROBE_ANIMATE` is set, to measure animation cost.
    fn subscription(&self) -> Subscription<Message> {
        if std::env::var_os("PROBE_ANIMATE").is_some() {
            window::frames().map(Message::Frame)
        } else {
            Subscription::none()
        }
    }

    fn view(&self) -> Element<'_, Message> {
        let body = match &self.info {
            Some(i) => column![
                text(format!("backend: {}", i.graphics_backend)),
                text(format!("adapter: {}", i.graphics_adapter)),
                text(format!("cpu adapter: {}", LogCapture::adapter_is_cpu())),
                text(format!(
                    "alpha non-opaque: {:?}",
                    LogCapture::alpha_non_opaque()
                )),
            ],
            None => column![text("probing")],
        };
        container(body.push(progress_bar(0.0..=1.0, self.phase)).spacing(8))
            .padding(24)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(1000)).await;
}
