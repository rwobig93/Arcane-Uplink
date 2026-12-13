//! Scrolls a 50k row table. Run with `cargo run -p uplink-app --example table_bench --release`.
//! Keys: Up/Down/PageUp/PageDown/Home/End move the selection, Enter activates; click headers to
//! sort and drag the Name column edge to resize.

use iced::widget::{container, text};
use iced::{Element, Length, Subscription, Task, Theme};
use uplink_app::kit::table::{
    table, Column, Outcome, TableKey, TableMessage, TableState, TreeInfo,
};
use uplink_app::theme::Palette;

const ROWS: u32 = 100_000;

struct Row {
    id: u32,
    name: String,
    value: u32,
}

#[derive(Debug, Clone)]
enum Message {
    Table(TableMessage),
    Key(TableKey),
}

struct Bench {
    rows: Vec<Row>,
    columns: Vec<Column<Row, Message>>,
    state: TableState,
    status: String,
}

fn id_cell(row: &Row) -> Element<'_, Message> {
    text(row.id.to_string()).size(13).into()
}

fn name_cell(row: &Row) -> Element<'_, Message> {
    text(row.name.as_str()).size(13).into()
}

fn value_cell(row: &Row) -> Element<'_, Message> {
    text(row.value.to_string()).size(13).into()
}

impl Bench {
    fn new() -> Self {
        let rows: Vec<Row> = (0..ROWS)
            .map(|id| Row {
                id,
                name: format!("process-{:05}", (id * 7919) % ROWS),
                value: (id.wrapping_mul(2_654_435_761)) % 10_000,
            })
            .collect();
        let columns = vec![
            Column::new("id", "Id", id_cell)
                .fixed(90.0)
                .sortable(|a: &Row, b: &Row| a.id.cmp(&b.id)),
            Column::new("name", "Name", name_cell)
                .fixed(240.0)
                .resizable()
                .sortable(|a: &Row, b: &Row| a.name.cmp(&b.name)),
            Column::new("value", "Value", value_cell)
                .fill(1)
                .sortable(|a: &Row, b: &Row| a.value.cmp(&b.value)),
        ];
        let mut state = TableState::default();
        state.apply(&rows, &columns);
        Self {
            rows,
            columns,
            state,
            status: String::new(),
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        let outcome = match message {
            Message::Table(m) => self.state.update(m, &self.rows, &self.columns),
            Message::Key(k) => self.state.navigate(k),
        };
        match outcome {
            Outcome::Selected(i) => self.status = format!("selected {i}"),
            Outcome::Activated(i) => self.status = format!("activated {i}"),
            _ => {}
        }
        self.state.scroll_task()
    }

    fn view(&self) -> Element<'_, Message> {
        let palette = Palette::default();
        let no_tree: Option<fn(&Row) -> TreeInfo> = None;
        iced::widget::column![
            container(table(
                &self.state,
                &self.rows,
                &self.columns,
                palette,
                no_tree,
                Message::Table,
            ))
            .height(Length::Fill),
            text(self.status.as_str()).size(12),
        ]
        .into()
    }

    fn subscription(&self) -> Subscription<Message> {
        iced::event::listen_with(|event, _, _| match event {
            iced::Event::Keyboard(iced::keyboard::Event::KeyPressed { key, .. }) => {
                TableKey::from_key(&key).map(Message::Key)
            }
            _ => None,
        })
    }

    fn theme(&self) -> Theme {
        Palette::default().to_theme()
    }
}

fn main() -> iced::Result {
    iced::application(Bench::new, Bench::update, Bench::view)
        .subscription(Bench::subscription)
        .theme(Bench::theme)
        .run()
}
