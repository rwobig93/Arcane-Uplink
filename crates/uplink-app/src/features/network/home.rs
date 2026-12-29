//! The "no home location set" prompt: locate through the OS, or enter coordinates by hand.
//!
//! The manual form only appears once a locate attempt has failed, directly under the error that
//! tells the user to enter coordinates manually.

use iced::widget::{column, row, text};
use iced::{Element, Length, Task};

use super::lib::geolocation::{parse_pair, resolve_current_location};
use super::Message;
use crate::config::{HomeLocation, UiConfig};
use crate::kit::badge::{Badge, Tone};
use crate::kit::coordinate_field::{help_modal, CoordinateInput};
use crate::kit::focus_button::focus_button;
use crate::kit::panel::Panel;
use crate::shell::ctx::AppCtx;
use crate::theme::{ButtonKind, Palette};

#[derive(Debug, Default)]
pub struct HomeLocationPrompt {
    resolving: bool,
    error: Option<String>,
    coordinates: CoordinateInput,
}

impl HomeLocationPrompt {
    /// The prompt shows while no home location was ever set and the user has not dismissed it.
    pub fn is_visible(config: &UiConfig) -> bool {
        config.home_location.is_none() && !config.home_banner_ignored
    }

    /// The help dialog, or coordinates typed into a prompt that still shows.
    pub fn blocks_restart(&self, config: &UiConfig) -> bool {
        self.coordinates.help_open
            || (Self::is_visible(config) && !self.coordinates.text.trim().is_empty())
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

    pub fn set_coordinates(&mut self, text: String) {
        self.coordinates.set_text(text);
    }

    pub fn open_help(&mut self) {
        self.coordinates.open_help();
    }

    pub fn close_help(&mut self) {
        self.coordinates.close_help();
    }

    /// Layers the coordinate help dialog over the whole page while it is open.
    pub fn with_help<'a>(&self, page: Element<'a, Message>, p: Palette) -> Element<'a, Message> {
        if self.coordinates.help_open {
            help_modal(page, p, Message::HomeCloseHelp)
        } else {
            page
        }
    }

    pub fn submit(&mut self, ctx: &mut AppCtx) {
        match parse_pair(&self.coordinates.text) {
            Ok(location) => {
                self.error = None;
                // Shows the converted decimal value so a user who typed minutes can confirm
                // where it landed.
                self.coordinates
                    .set_text(format!("{:.6}, {:.6}", location.lat, location.lon));
                Self::save(location, ctx);
            }
            Err(message) => self.coordinates.set_error(Some(message)),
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
        column![
            text("Enter your coordinates by hand. Decimal degrees and degrees-minutes-seconds both work.")
                .size(12)
                .color(p.text_secondary),
            row![
                self.coordinates.view(
                    p,
                    Message::HomeCoordinates,
                    Message::HomeSubmit,
                    Message::HomeOpenHelp,
                ),
                focus_button(p, text("Save").size(13))
                    .padding([6, 12])
                    .style(p.button(ButtonKind::Primary))
                    .on_press(Message::HomeSubmit),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Start),
        ]
        .spacing(6)
        .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_state_follows_open_and_close() {
        let mut prompt = HomeLocationPrompt::default();
        prompt.open_help();
        assert!(prompt.coordinates.help_open);
        prompt.close_help();
        assert!(!prompt.coordinates.help_open);
    }

    #[test]
    fn editing_clears_a_stale_error() {
        let mut prompt = HomeLocationPrompt::default();
        prompt.coordinates.set_error(Some("bad".into()));
        prompt.set_coordinates("1, 2".into());
        assert!(prompt.coordinates.error.is_none());
    }

    fn detached() -> (tokio::runtime::Runtime, AppCtx) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        ctx.update_config(|c| *c = UiConfig::default());
        (runtime, ctx)
    }

    #[test]
    fn submitting_a_pair_saves_the_home_location() {
        let (_rt, mut ctx) = detached();
        let mut prompt = HomeLocationPrompt::default();
        prompt.set_coordinates("27.447333927417166, -41.846271370591765".into());
        prompt.submit(&mut ctx);
        let location = ctx.ui.home_location.expect("location saved");
        assert!((location.lat - 27.447333927417166).abs() < 1e-6);
        assert!((location.lon + 41.846271370591765).abs() < 1e-6);
        assert!(prompt.coordinates.error.is_none());
    }

    #[test]
    fn submitting_invalid_text_saves_nothing_and_shows_the_error() {
        let (_rt, mut ctx) = detached();
        let mut prompt = HomeLocationPrompt::default();
        prompt.set_coordinates("95, x".into());
        prompt.submit(&mut ctx);
        assert_eq!(ctx.ui.home_location, None);
        assert!(prompt.coordinates.error.is_some());
    }
}
