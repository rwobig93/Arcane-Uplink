//! Home location panel: the home location that anchors the Network map's arcs.
//!
//! "Use my current location" asks the operating system's location service; manual entry always
//! works, including where that service is unavailable or denied.

use iced::widget::{column, row};
use iced::{Alignment, Element, Task};

use super::form::{action, error_line, hint, panel};
use crate::config::{HomeLocation, UiConfig};
use crate::features::network::lib::geolocation::{parse_pair, resolve_current_location};
use crate::kit::badge::{Badge, Tone};
use crate::kit::coordinate_field::{help_modal, CoordinateInput};
use crate::kit::modal;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::theme::ButtonKind;

#[derive(Debug, Clone)]
pub enum Message {
    Locate,
    Located(Result<HomeLocation, String>),
    Clear,
    Coordinates(String),
    Submit,
    OpenHelp,
    CloseHelp,
}

#[derive(Debug, Default)]
pub struct State {
    resolving: bool,
    error: Option<String>,
    coordinates: CoordinateInput,
}

impl State {
    /// The help dialog, or typed coordinates that are not the stored location.
    pub fn blocks_restart(&self, config: &UiConfig) -> bool {
        let text = self.coordinates.text.trim();
        let stored = config
            .home_location
            .map(|home| format!("{:.6}, {:.6}", home.lat, home.lon));
        self.coordinates.help_open || (!text.is_empty() && stored.as_deref() != Some(text))
    }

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
            Message::Coordinates(text) => self.coordinates.set_text(text),
            Message::OpenHelp => self.coordinates.open_help(),
            Message::CloseHelp => self.coordinates.close_help(),
            Message::Submit => match parse_pair(&self.coordinates.text) {
                Ok(location) => {
                    self.error = None;
                    // Echo the converted decimal value so a user who typed minutes can confirm
                    // where it landed.
                    self.coordinates
                        .set_text(format!("{:.6}, {:.6}", location.lat, location.lon));
                    ctx.update_config(|c| c.home_location = Some(location));
                }
                Err(message) => self.coordinates.set_error(Some(message)),
            },
        }
        Task::none()
    }

    pub fn view_panel<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        let current = match ctx.config.home_location {
            Some(location) => {
                Badge::new(format!("{:.3}, {:.3}", location.lat, location.lon)).tone(Tone::Success)
            }
            None => Badge::new("No location set"),
        };
        let mut actions = row![
            current.view(p),
            action(
                if self.resolving {
                    "Locating..."
                } else {
                    crate::copy::USE_CURRENT_LOCATION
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
                "Your home location is used to draw connection lines on the Network map. \
                 \"Use my current location\" asks your operating system, which may use Wi-Fi to \
                 find you. Arcane Uplink itself does not send your location anywhere.",
                p,
            ),
            actions,
        ]
        .spacing(12);
        if let Some(error) = &self.error {
            body = body.push(error_line(error.as_str(), p));
        }
        body = body
            .push(hint(
                "Or paste coordinates from a map. Decimal degrees and degrees-minutes-seconds \
                 both work.",
                p,
            ))
            .push(self.coordinates.view(
                p,
                Message::Coordinates,
                Message::Submit,
                Message::OpenHelp,
            ))
            .push(action(
                "Save location",
                Some(Message::Submit),
                ButtonKind::Primary,
                p,
            ));
        panel("Home location", body, p)
    }

    /// The coordinate help dialog while it is open.
    pub fn help_dialog<'a, M: Clone + 'a>(
        &self,
        ctx: &ViewCtx,
        on_close: M,
    ) -> Option<Element<'a, M>> {
        self.coordinates
            .help_open
            .then(|| help_modal(modal::blank(), ctx.palette, on_close))
    }
}

#[cfg(test)]
impl State {
    /// Opens a dialog and returns the message that closes it.
    pub fn open_test_dialog(&mut self) -> Message {
        self.coordinates.open_help();
        Message::CloseHelp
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
        let _ = state.update(
            Message::Coordinates("27.447333927417166, -41.846271370591765".into()),
            &mut ctx,
        );
        let _ = state.update(Message::Submit, &mut ctx);
        let location = ctx.ui.home_location.expect("location saved");
        assert!((location.lat - 27.447333927417166).abs() < 1e-6);
        assert!((location.lon + 41.846271370591765).abs() < 1e-6);
        assert_eq!(state.coordinates.text, "27.447334, -41.846271");
        assert!(state.coordinates.error.is_none());
    }

    #[test]
    fn invalid_entry_keeps_the_config_and_reports_the_error() {
        let (_rt, mut ctx) = ctx();
        let mut state = State::default();
        let _ = state.update(Message::Coordinates("95, x".into()), &mut ctx);
        let _ = state.update(Message::Submit, &mut ctx);
        assert_eq!(ctx.ui.home_location, None);
        assert!(state.coordinates.error.is_some());
    }

    #[test]
    fn help_dialog_opens_and_closes() {
        let (_rt, mut ctx) = ctx();
        let mut state = State::default();
        let _ = state.update(Message::OpenHelp, &mut ctx);
        assert!(state.coordinates.help_open);
        let _ = state.update(Message::CloseHelp, &mut ctx);
        assert!(!state.coordinates.help_open);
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
