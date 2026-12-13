//! About screen: versions, graphics mode, links and third-party attribution.

pub mod attribution;
pub mod links;

use iced::widget::{column, row, scrollable, text};
use iced::{Alignment, Element, Length, Subscription, Task};
use uplink_core::SafeUrl;
use uplink_host::shell_actions::{ShellActionError, ShellActions};

use self::attribution::{ATTRIBUTIONS, DBIP_ATTRIBUTION_TEXT, DBIP_ATTRIBUTION_URL};
use crate::kit::focus_button::focus_button;
use crate::kit::panel::Panel;
use crate::kit::toast::ToastOptions;
use crate::platform::renderer::RendererInfo;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::theme::{ButtonKind, Palette};

const APP_NAME: &str = "Arcane Uplink";
const LICENSE_NAME: &str = "MIT";

#[derive(Debug, Default)]
pub struct State {}

#[derive(Debug, Clone)]
pub enum Message {
    /// Opens `url` in the default browser.
    Open(String),
}

impl State {
    pub fn new(_ctx: &AppCtx) -> Self {
        Self {}
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        match message {
            Message::Open(url) => {
                let opened = SafeUrl::parse(&url, false)
                    .map_err(|error| ShellActionError::Launch(error.to_string()))
                    .and_then(|url| ShellActions::open_url(&url));
                if let Err(error) = opened {
                    tracing::warn!(%error, %url, "could not open the link");
                    ctx.toast(
                        ToastOptions::error(crate::copy::shell_action_failed(&error))
                            .title("Could not open the link"),
                    );
                }
                Task::none()
            }
        }
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        let renderer = RendererInfo::current();
        let agent_version = ctx
            .agent
            .map_or("Not connected", |a| a.agent_version.as_str());
        let backend = match &renderer.adapter_name {
            Some(adapter) => format!("{} ({adapter})", renderer.backend_label()),
            None => renderer.backend_label().to_owned(),
        };

        let facts = column![
            fact("Name", APP_NAME, p),
            fact("Version", env!("CARGO_PKG_VERSION"), p),
            fact("Service version", agent_version, p),
            fact(crate::copy::GRAPHICS_MODE, &backend, p),
            row![
                text("License")
                    .size(13)
                    .color(p.text_secondary)
                    .width(FACT_LABEL_WIDTH),
                link(LICENSE_NAME, links::license_url(), p),
            ]
            .align_y(Alignment::Center),
        ]
        .spacing(6);

        let link_list = column![
            link("Source code", links::SOURCE_CODE_URL.to_owned(), p),
            link("Documentation", links::documentation_url(), p),
            link("Third-party notices", links::third_party_notices_url(), p),
        ]
        .spacing(4)
        .align_x(Alignment::Start);

        let mut credits = column![text(
            "Arcane Uplink includes these open-source projects. Their licenses require the credits below."
        )
        .size(12)
        .color(p.text_secondary)]
        .spacing(8);
        for entry in ATTRIBUTIONS {
            credits = credits.push(
                row![
                    link(entry.name, entry.url.to_owned(), p),
                    text(format!("{} - {}", entry.used_for, entry.license))
                        .size(12)
                        .color(p.text_secondary),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            );
        }

        let dbip = column![
            text(
                "IP geolocation data is provided by DB-IP Lite under a Creative Commons \
                 Attribution 4.0 International license, which requires this notice to remain \
                 visible in the app:"
            )
            .size(12)
            .color(p.text_secondary),
            link(DBIP_ATTRIBUTION_TEXT, DBIP_ATTRIBUTION_URL.to_owned(), p),
        ]
        .spacing(6);

        let content = column![
            text("About").size(22).color(p.text),
            Panel::new(facts).title("Application").view(p),
            Panel::new(link_list).title("Links").view(p),
            Panel::new(credits).title("Third-party credits").view(p),
            Panel::new(dbip).title("DB-IP Lite attribution").view(p),
        ]
        .spacing(14)
        .padding(20)
        .width(Length::Fill);
        scrollable(content).style(p.scrollable()).into()
    }

    pub fn subscription(&self, _ctx: &AppCtx) -> Subscription<Message> {
        Subscription::none()
    }
}

const FACT_LABEL_WIDTH: f32 = 130.0;

fn fact<'a>(label: &'a str, value: &str, p: Palette) -> Element<'a, Message> {
    row![
        text(label)
            .size(13)
            .color(p.text_secondary)
            .width(FACT_LABEL_WIDTH),
        text(value.to_owned()).size(13),
    ]
    .align_y(Alignment::Center)
    .into()
}

/// A text-style button that opens `url`.
fn link<'a>(label: &str, url: String, p: Palette) -> Element<'a, Message> {
    focus_button(p, text(label.to_owned()).size(13).color(p.accent))
        .padding([2, 0])
        .style(p.button(ButtonKind::Text))
        .on_press(Message::Open(url))
        .into()
}
