//! The "no home location set" prompt: locate through the OS, or enter coordinates by hand.
//!
//! The manual form only appears once a locate attempt has failed, directly under the error that
//! tells the user to enter coordinates manually.

use iced::widget::{column, row, text, text_input};
use iced::{Alignment, Element, Length, Task};

use super::lib::geolocation::{
    parse_coordinates, resolve_current_location, CoordinateErrors, CoordinateParse,
};
use super::Message;
use crate::config::{HomeLocation, UiConfig};
use crate::kit::badge::{Badge, Tone};
use crate::kit::focus_button::focus_button;
use crate::kit::panel::Panel;
use crate::shell::ctx::AppCtx;
use crate::theme::{ButtonKind, Palette};

#[derive(Debug, Default)]
pub struct HomeLocationPrompt {
    resolving: bool,
    error: Option<String>,
    lat_text: String,
    lon_text: String,
    field_errors: CoordinateErrors,
}

impl HomeLocationPrompt {
    /// The prompt shows while no home location was ever set and the user has not dismissed it.
    pub fn is_visible(config: &UiConfig) -> bool {
        config.home_location.is_none() && !config.home_banner_ignored
    }

    pub fn locate(&mut self) -> Task<Message> {
        if self.resolving {
            return Task::none();
        }
        self.resolving = true;
        self.error = None;
        Task::perform(resolve_current_location(), Message::HomeLocated)
    }

    pub fn located(&mut self, result: Result<HomeLocation, String>, ctx: &mut AppCtx) {
        self.resolving = false;
        match result {
            Ok(location) => Self::save(location, ctx),
            Err(message) => self.error = Some(message),
        }
    }

    pub fn ignore(&mut self, ctx: &mut AppCtx) {
        ctx.update_config(|config| config.home_banner_ignored = true);
    }

    pub fn set_lat(&mut self, text: String) {
        self.lat_text = text;
    }

    pub fn set_lon(&mut self, text: String) {
        self.lon_text = text;
    }

    pub fn submit(&mut self, ctx: &mut AppCtx) {
        match parse_coordinates(&self.lat_text, &self.lon_text) {
            CoordinateParse::Ok(location) => {
                self.field_errors = CoordinateErrors::default();
                self.error = None;
                // Shows the converted decimal value so a user who typed minutes or a whole
                // pasted pair can confirm where it landed.
                self.lat_text = format!("{:.6}", location.lat);
                self.lon_text = format!("{:.6}", location.lon);
                Self::save(location, ctx);
            }
            CoordinateParse::Invalid(errors) => self.field_errors = errors,
        }
    }

    fn save(location: HomeLocation, ctx: &mut AppCtx) {
        ctx.update_config(|config| config.home_location = Some(location));
    }

    pub fn view<'a>(&'a self, p: Palette) -> Element<'a, Message> {
        let locate_label = if self.resolving {
            "Locating..."
        } else {
            crate::copy::USE_CURRENT_LOCATION
        };
        let actions = row![
            focus_button(p, text(locate_label).size(13))
                .padding([6, 12])
                .style(p.button(ButtonKind::Primary))
                .on_press_maybe((!self.resolving).then_some(Message::HomeLocate)),
            focus_button(p, text("Not now").size(13))
                .padding([6, 12])
                .style(p.button(ButtonKind::Ghost))
                .on_press(Message::HomeIgnore),
        ]
        .spacing(8);

        let mut body = column![
            text(
                "Set a home location to draw connection arcs on the map. Without one, the map \
                 still shows remote servers, just without arcs."
            )
            .size(13)
            .color(p.text_secondary),
            actions,
        ]
        .spacing(10);
        if let Some(error) = &self.error {
            body = body
                .push(Badge::new(error.clone()).tone(Tone::Danger).view(p))
                .push(self.form(p));
        }
        Panel::new(body)
            .title("No home location yet")
            .width(Length::Fill)
            .view(p)
    }

    fn form<'a>(&'a self, p: Palette) -> Element<'a, Message> {
        let mut form = column![
            text("Enter your coordinates by hand. Decimal degrees and degrees-minutes-seconds both work.")
                .size(12)
                .color(p.text_secondary),
            row![
                text_input("Latitude, e.g. 47.6062 or 47°36′22.3″N", &self.lat_text)
                    .on_input(Message::HomeLat)
                    .on_submit(Message::HomeSubmit)
                    .size(13)
                    .padding([6, 10])
                    .style(p.text_input()),
                text_input("Longitude, e.g. -122.3321 or 122°19′55.6″W", &self.lon_text)
                    .on_input(Message::HomeLon)
                    .on_submit(Message::HomeSubmit)
                    .size(13)
                    .padding([6, 10])
                    .style(p.text_input()),
                focus_button(p, text("Save").size(13))
                    .padding([6, 12])
                    .style(p.button(ButtonKind::Primary))
                    .on_press(Message::HomeSubmit),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ]
        .spacing(6);
        for error in [&self.field_errors.lat, &self.field_errors.lon]
            .into_iter()
            .flatten()
        {
            form = form.push(text(error.as_str()).size(12).color(p.danger));
        }
        form.into()
    }
}
