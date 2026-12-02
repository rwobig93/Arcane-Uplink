use std::time::Duration;

use iced::widget::{button, column, container, row, text};
use iced::{theme, window, Element, Length, Task, Theme};
use iced_glass_spike::{colors, with_alpha, LogCapture, Material};

pub fn main() -> iced::Result {
    LogCapture::install();
    iced::application(Glass::new, Glass::update, Glass::view)
        .title("Glass spike")
        .theme(|_: &Glass| Theme::Dark)
        .style(|_: &Glass, _| theme::Style {
            background_color: iced::Color::TRANSPARENT,
            text_color: colors::TEXT,
        })
        .window(window::Settings {
            transparent: true,
            decorations: false,
            blur: true,
            size: (900.0, 560.0).into(),
            ..window::Settings::default()
        })
        .run()
}

#[derive(Debug, Clone)]
enum Message {
    Id(Option<window::Id>),
    Apply(Material),
    Clear,
    Results(Vec<String>),
    Auto(Vec<String>),
    Close,
}

struct Glass {
    id: Option<window::Id>,
    log: Vec<String>,
    opacity: f32,
}

impl Glass {
    fn new() -> (Self, Task<Message>) {
        (
            Self {
                id: None,
                log: Vec::new(),
                opacity: 0.35,
            },
            window::oldest().map(Message::Id),
        )
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Id(id) => {
                self.id = id;
                if let (Some(id), true) = (id, std::env::var_os("GLASS_AUTOTEST").is_some()) {
                    return Task::future(settle()).then(move |_| {
                        window::run(id, |w| iced_glass_spike::apply_all(w)).map(Message::Auto)
                    });
                }
                Task::none()
            }
            Message::Apply(material) => match self.id {
                Some(id) => window::run(id, move |w| vec![material.apply(w)]).map(Message::Results),
                None => Task::none(),
            },
            Message::Clear => match self.id {
                Some(id) => window::run(id, |w| {
                    Material::ALL.iter().map(|m| m.clear(w)).collect::<Vec<_>>()
                })
                .map(Message::Results),
                None => Task::none(),
            },
            Message::Results(lines) => {
                self.log.extend(lines);
                Task::none()
            }
            Message::Auto(lines) => {
                println!("alpha lines: {:#?}", LogCapture::alpha_lines());
                println!("adapter is cpu: {}", LogCapture::adapter_is_cpu());
                println!("alpha non-opaque: {:?}", LogCapture::alpha_non_opaque());
                for line in &lines {
                    println!("vibrancy: {line}");
                }
                iced::exit()
            }
            Message::Close => iced::exit(),
        }
    }

    fn view(&self) -> Element<'_, Message> {
        let mut buttons = row![].spacing(8);
        for material in Material::ALL {
            buttons = buttons.push(button(material.label()).on_press(Message::Apply(material)));
        }
        buttons = buttons.push(button("Clear").on_press(Message::Clear));
        buttons = buttons.push(button("Close").on_press(Message::Close));

        let mut body = column![
            text("Glass spike - translucent panel over window material").size(22),
            text(format!("panel alpha {:.2}", self.opacity)).color(colors::TEXT_DIM),
            buttons,
        ]
        .spacing(12);
        for line in LogCapture::alpha_lines()
            .into_iter()
            .chain(self.log.iter().cloned())
        {
            body = body.push(text(line).size(12).color(colors::TEXT_DIM));
        }

        let alpha = self.opacity;
        container(
            container(body)
                .padding(24)
                .style(move |_| container::Style {
                    background: Some(with_alpha(colors::PANEL, alpha).into()),
                    border: iced::Border {
                        color: colors::ACCENT,
                        width: 1.0,
                        radius: 12.0.into(),
                    },
                    ..container::Style::default()
                }),
        )
        .padding(32)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(1500)).await;
}
