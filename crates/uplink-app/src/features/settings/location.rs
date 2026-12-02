//! Location tab: the home location that anchors the Network map's arcs.
//!
//! "Use current location" asks the operating system's location service; manual entry always
//! works, including where that service is unavailable or denied.

use iced::widget::{column, row};
use iced::{Alignment, Element, Task};

use super::form::{action, error_line, hint, panel, text_field};
use crate::config::HomeLocation;
use crate::features::network::lib::geolocation::{
    parse_coordinates, resolve_current_location, CoordinateErrors, CoordinateParse,
};
use crate::kit::badge::{Badge, Tone};
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::theme::ButtonKind;

#[derive(Debug, Clone)]
pub enum Message {
    Locate,
    Located(Result<HomeLocation, String>),
    Clear,
    Lat(String),
    Lon(String),
    Submit,
}

#[derive(Debug, Default)]
pub struct State {
    resolving: bool,
    error: Option<String>,
    lat_text: String,
    lon_text: String,
    field_errors: CoordinateErrors,
}

impl State {
    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        match message {
            Message::Locate => {
                if self.resolving {
                    return Task::none();
                }
                self.resolving = true;
                self.error = None;
                return Task::perform(resolve_current_location(), Message::Located);
            }
            Message::Located(result) => {
                self.resolving = false;
                match result {
                    Ok(location) => ctx.update_config(|c| c.home_location = Some(location)),
                    Err(message) => self.error = Some(message),
                }
            }
            Message::Clear => ctx.update_config(|c| c.home_location = None),
            Message::Lat(text) => self.lat_text = text,
            Message::Lon(text) => self.lon_text = text,
            Message::Submit => match parse_coordinates(&self.lat_text, &self.lon_text) {
                CoordinateParse::Ok(location) => {
                    self.field_errors = CoordinateErrors::default();
                    self.error = None;
                    // Echo the converted decimal value so a user who typed minutes or a whole
                    // pasted pair can confirm where it landed.
                    self.lat_text = format!("{:.6}", location.lat);
                    self.lon_text = format!("{:.6}", location.lon);
                    ctx.update_config(|c| c.home_location = Some(location));
                }
                CoordinateParse::Invalid(errors) => self.field_errors = errors,
            },
        }
        Task::none()
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        let current = match ctx.config.home_location {
            Some(location) => {
                Badge::new(format!("{:.3}, {:.3}", location.lat, location.lon)).tone(Tone::Success)
            }
            None => Badge::new("Not set"),
        };
        let mut actions = row![
            current.view(p),
            action(
                if self.resolving {
                    "Locating..."
                } else {
                    "Use current location"
                },
                (!self.resolving).then_some(Message::Locate),
                ButtonKind::Primary,
                p,
            ),
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        if ctx.config.home_location.is_some() {
            actions = actions.push(action("Clear", Some(Message::Clear), ButtonKind::Ghost, p));
        }

        let mut body = column![
            hint(
                "Used to draw connection arcs on the Network page's map. \"Use current location\" \
                 asks your operating system's location service, which may use its own provider \
                 (for example Wi-Fi lookups); this app itself sends no data to any external \
                 service.",
                p,
            ),
            actions,
        ]
        .spacing(12);
        if let Some(error) = &self.error {
            body = body.push(error_line(error.as_str(), p));
        }
        body = body.push(hint(
            "Enter coordinates manually (decimal degrees, degrees-minutes, or degrees-minutes-seconds)",
            p,
        ));
        body = body.push(
            row![
                text_field(
                    "Latitude, e.g. 47.6062",
                    &self.lat_text,
                    Some(Message::Lat),
                    240,
                    p
                ),
                text_field(
                    "Longitude, e.g. -122.3321",
                    &self.lon_text,
                    Some(Message::Lon),
                    240,
                    p
                ),
                action(
                    "Set location",
                    Some(Message::Submit),
                    ButtonKind::Primary,
                    p
                ),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );
        for error in [&self.field_errors.lat, &self.field_errors.lon]
            .into_iter()
            .flatten()
        {
            body = body.push(error_line(error.as_str(), p));
        }
        panel("Home location", body, p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::settings::testing::ctx;

    #[test]
    fn manual_entry_writes_the_home_location() {
        let (_rt, mut ctx) = ctx();
        let mut state = State::default();
        let _ = state.update(Message::Lat("47.6062".into()), &mut ctx);
        let _ = state.update(Message::Lon("-122.3321".into()), &mut ctx);
        let _ = state.update(Message::Submit, &mut ctx);
        let location = ctx.ui.home_location.expect("location saved");
        assert!((location.lat - 47.6062).abs() < 1e-9);
        assert!((location.lon + 122.3321).abs() < 1e-9);
        assert_eq!(state.lat_text, "47.606200");
    }

    #[test]
    fn invalid_entry_keeps_the_config_and_reports_errors() {
        let (_rt, mut ctx) = ctx();
        let mut state = State::default();
        let _ = state.update(Message::Lat("95".into()), &mut ctx);
        let _ = state.update(Message::Lon("x".into()), &mut ctx);
        let _ = state.update(Message::Submit, &mut ctx);
        assert_eq!(ctx.ui.home_location, None);
        assert!(state.field_errors.lat.is_some());
        assert!(state.field_errors.lon.is_some());
    }

    #[test]
    fn locate_results_and_clear_write_the_config() {
        let (_rt, mut ctx) = ctx();
        let mut state = State::default();
        let found = HomeLocation { lat: 1.0, lon: 2.0 };
        let _ = state.update(Message::Located(Ok(found)), &mut ctx);
        assert_eq!(ctx.ui.home_location, Some(found));
        let _ = state.update(Message::Clear, &mut ctx);
        assert_eq!(ctx.ui.home_location, None);
    }

    #[test]
    fn failed_lookup_is_shown_and_does_not_change_the_config() {
        let (_rt, mut ctx) = ctx();
        let mut state = State {
            resolving: true,
            ..State::default()
        };
        let _ = state.update(Message::Located(Err("denied".into())), &mut ctx);
        assert!(!state.resolving);
        assert_eq!(state.error.as_deref(), Some("denied"));
        assert_eq!(ctx.ui.home_location, None);
    }
}
