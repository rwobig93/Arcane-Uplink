use std::time::Duration;

use iced::widget::{button, column, container, mouse_area, row, space, stack, text};
use iced::window::Direction;
use iced::{mouse, theme, window, Alignment, Element, Length, Size, Task, Theme};
use iced_glass_spike::{colors, LogCapture};

const GRIP: f32 = 6.0;

pub fn main() -> iced::Result {
    LogCapture::install();
    iced::application(Chrome::new, Chrome::update, Chrome::view)
        .title("Chrome spike")
        .theme(|_: &Chrome| Theme::Dark)
        .style(|_: &Chrome, _| theme::Style {
            background_color: colors::BASE,
            text_color: colors::TEXT,
        })
        .window(window::Settings {
            decorations: false,
            resizable: true,
            min_size: Some(Size::new(480.0, 320.0)),
            size: (900.0, 560.0).into(),
            ..window::Settings::default()
        })
        .run()
}

#[derive(Debug, Clone)]
enum Message {
    Id(Option<window::Id>),
    Drag,
    Resize(Direction),
    Minimize,
    ToggleMaximize,
    SystemMenu,
    ToggleDecorations,
    Close,
    Sized(&'static str, Size),
    Maximized(bool),
    Step(u8),
}

struct Chrome {
    id: Option<window::Id>,
    custom_bar: bool,
    maximized: bool,
    log: Vec<String>,
}

impl Chrome {
    fn new() -> (Self, Task<Message>) {
        (
            Self {
                id: None,
                custom_bar: true,
                maximized: false,
                log: Vec::new(),
            },
            window::oldest().map(Message::Id),
        )
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        let Some(id) = self.id.or(match message {
            Message::Id(id) => id,
            _ => None,
        }) else {
            return Task::none();
        };
        match message {
            Message::Id(_) => {
                self.id = Some(id);
                if std::env::var_os("CHROME_AUTOTEST").is_some() {
                    return Task::future(settle()).map(|_| Message::Step(0));
                }
                Task::none()
            }
            Message::Drag => window::drag(id),
            Message::Resize(direction) => window::drag_resize(id, direction),
            Message::Minimize => window::minimize(id, true),
            Message::ToggleMaximize => {
                self.maximized = !self.maximized;
                window::toggle_maximize(id)
            }
            Message::SystemMenu => window::show_system_menu(id),
            Message::ToggleDecorations => {
                self.custom_bar = !self.custom_bar;
                window::toggle_decorations(id)
            }
            Message::Close => iced::exit(),
            Message::Sized(label, size) => {
                let line = format!("{label}: inner {}x{}", size.width, size.height);
                println!("{line}");
                self.log.push(line);
                Task::none()
            }
            Message::Maximized(state) => {
                println!("is_maximized: {state}");
                self.maximized = state;
                Task::none()
            }
            Message::Step(step) => self.autotest(id, step),
        }
    }

    /// Scripted run: measure inner size around a decorations toggle and a maximise cycle.
    fn autotest(&mut self, id: window::Id, step: u8) -> Task<Message> {
        let next = move |n: u8| Task::future(settle()).map(move |_| Message::Step(n));
        match step {
            0 => window::size(id)
                .map(|s| Message::Sized("start (undecorated)", s))
                .chain(window::toggle_decorations(id))
                .chain(next(1)),
            1 => window::size(id)
                .map(|s| Message::Sized("after toggle_decorations (native frame)", s))
                .chain(window::toggle_decorations(id))
                .chain(next(2)),
            2 => window::size(id)
                .map(|s| Message::Sized("after second toggle (undecorated)", s))
                .chain(window::toggle_maximize(id))
                .chain(next(3)),
            3 => window::is_maximized(id)
                .map(Message::Maximized)
                .chain(window::size(id).map(|s| Message::Sized("maximized", s)))
                .chain(window::show_system_menu(id))
                .chain(next(4)),
            _ => {
                println!("system menu call issued without error");
                iced::exit()
            }
        }
    }

    fn view(&self) -> Element<'_, Message> {
        let content = column![self.title_bar(), self.body()];
        stack![content, Self::grips()].into()
    }

    fn title_bar(&self) -> Element<'_, Message> {
        if !self.custom_bar {
            return space::vertical().height(0).into();
        }
        let caption = |label: &'static str, msg: Message| {
            button(text(label).size(14)).on_press(msg).padding([4, 12])
        };
        let drag = mouse_area(
            container(text("Arcane Uplink - chrome spike").size(14))
                .padding([6, 12])
                .width(Length::Fill),
        )
        .on_press(Message::Drag)
        .on_double_click(Message::ToggleMaximize)
        .on_right_press(Message::SystemMenu);

        container(
            row![
                drag,
                caption("Menu", Message::SystemMenu),
                caption("_", Message::Minimize),
                caption(
                    if self.maximized { "[ ]" } else { "[]" },
                    Message::ToggleMaximize
                ),
                caption("X", Message::Close),
            ]
            .align_y(Alignment::Center)
            .spacing(2),
        )
        .style(|_| container::Style {
            background: Some(colors::PANEL.into()),
            border: iced::Border {
                color: colors::ACCENT,
                width: 1.0,
                ..Default::default()
            },
            ..container::Style::default()
        })
        .into()
    }

    fn body(&self) -> Element<'_, Message> {
        let mut body = column![
            text(if self.custom_bar {
                "Custom title bar active"
            } else {
                "Native frame active"
            })
            .size(20),
            button("Toggle native decorations").on_press(Message::ToggleDecorations),
        ]
        .spacing(12);
        for line in &self.log {
            body = body.push(text(line.clone()).size(12).color(colors::TEXT_DIM));
        }
        container(body)
            .padding(24)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    /// Eight invisible resize zones over the window edge; only shown while the bar is custom.
    fn grips() -> Element<'static, Message> {
        let zone = |w: Length, h: Length, d: Direction, i: mouse::Interaction| {
            mouse_area(space().width(w).height(h))
                .on_press(Message::Resize(d))
                .interaction(i)
        };
        let corner = |d, i| zone(Length::Fixed(GRIP * 2.0), Length::Fixed(GRIP), d, i);
        let top = row![
            corner(
                Direction::NorthWest,
                mouse::Interaction::ResizingDiagonallyDown
            ),
            zone(
                Length::Fill,
                Length::Fixed(GRIP),
                Direction::North,
                mouse::Interaction::ResizingVertically
            ),
            corner(
                Direction::NorthEast,
                mouse::Interaction::ResizingDiagonallyUp
            ),
        ];
        let middle = row![
            zone(
                Length::Fixed(GRIP),
                Length::Fill,
                Direction::West,
                mouse::Interaction::ResizingHorizontally
            ),
            space().width(Length::Fill),
            zone(
                Length::Fixed(GRIP),
                Length::Fill,
                Direction::East,
                mouse::Interaction::ResizingHorizontally
            ),
        ]
        .height(Length::Fill);
        let bottom = row![
            corner(
                Direction::SouthWest,
                mouse::Interaction::ResizingDiagonallyUp
            ),
            zone(
                Length::Fill,
                Length::Fixed(GRIP),
                Direction::South,
                mouse::Interaction::ResizingVertically
            ),
            corner(
                Direction::SouthEast,
                mouse::Interaction::ResizingDiagonallyDown
            ),
        ];
        column![top, middle, bottom].into()
    }
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(1200)).await;
}
