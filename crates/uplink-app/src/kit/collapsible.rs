//! Collapsible section with a free-form header and a separate chevron toggle.
//!
//! The open flag lives in the persisted `ui_state` store under a stable key. Owners read it
//! with [`UiStateToggle::is_open`], map the emitted [`UiStateToggle`] into their own message
//! once, and write it back with [`UiStateToggle::apply`]. Only the chevron toggles; clicks on
//! header content (switches, chips) reach their own handlers.

use iced::widget::{button, column, container, row, text};
use iced::{Alignment, Background, Border, Element, Length, Theme};

use crate::kit::focus_button::focus_button;
use crate::shell::ctx::AppCtx;
use crate::theme::color::with_alpha;
use crate::theme::Palette;

/// A requested open state for the section stored under `key`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiStateToggle {
    pub key: String,
    pub open: bool,
}

impl UiStateToggle {
    /// The stored open state, or `default_open` when the key is absent.
    pub fn is_open(ctx: &AppCtx, key: &str, default_open: bool) -> bool {
        ctx.ui.ui_state_bool(key, default_open)
    }

    /// Persists the requested state; a value equal to `default_open` drops the key.
    pub fn apply(ctx: &mut AppCtx, toggle: &UiStateToggle, default_open: bool) {
        ctx.set_ui_state(&toggle.key, toggle.open, default_open);
    }
}

pub struct Collapsible<'a, M> {
    key: String,
    open: bool,
    header: Element<'a, M>,
    body: Element<'a, M>,
}

impl<'a, M: Clone + 'a> Collapsible<'a, M> {
    /// `open` is the owner's current state, read through [`UiStateToggle::is_open`].
    pub fn new(
        key: impl Into<String>,
        open: bool,
        header: impl Into<Element<'a, M>>,
        body: impl Into<Element<'a, M>>,
    ) -> Self {
        Self {
            key: key.into(),
            open,
            header: header.into(),
            body: body.into(),
        }
    }

    /// The toggle the chevron emits for the current state.
    pub fn chevron_toggle(&self) -> UiStateToggle {
        UiStateToggle {
            key: self.key.clone(),
            open: !self.open,
        }
    }

    /// `map` turns the chevron's [`UiStateToggle`] into the owner's message.
    pub fn view(self, p: Palette, map: impl Fn(UiStateToggle) -> M + 'a) -> Element<'a, M> {
        let message = map(self.chevron_toggle());
        let marker = if self.open { "\u{2212}" } else { "+" };
        let chevron = focus_button(p, text(marker).size(14).color(p.accent).width(14))
            .padding([6, 10])
            .ring_radius(8.0)
            .on_press(message)
            .style(move |_: &Theme, status| {
                let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
                button::Style {
                    background: Some(Background::Color(with_alpha(
                        p.accent,
                        if hovered { 0.1 } else { 0.0 },
                    ))),
                    text_color: p.text,
                    border: Border {
                        radius: 8.0.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }
            });

        let header = row![container(self.header).width(Length::Fill), chevron]
            .spacing(8)
            .padding([4, 8])
            .align_y(Alignment::Center);

        let mut layout = column![header];
        if self.open {
            layout = layout.push(container(self.body).padding([4, 12]));
        }
        container(layout)
            .width(Length::Fill)
            .style(move |_: &Theme| container::Style {
                text_color: Some(p.text),
                background: Some(Background::Color(p.raised)),
                border: Border {
                    color: p.border,
                    width: 1.0,
                    radius: 10.0.into(),
                },
                ..Default::default()
            })
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collapsible(open: bool) -> Collapsible<'static, UiStateToggle> {
        Collapsible::new("k", open, text("header"), text("body"))
    }

    fn ctx() -> (tokio::runtime::Runtime, AppCtx) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let ctx = AppCtx::detached(runtime.handle().clone());
        (runtime, ctx)
    }

    #[test]
    fn chevron_requests_the_opposite_state() {
        assert_eq!(
            collapsible(false).chevron_toggle(),
            UiStateToggle {
                key: "k".into(),
                open: true
            }
        );
        assert!(!collapsible(true).chevron_toggle().open);
    }

    #[test]
    fn view_builds_open_and_closed() {
        let (_rt, ctx) = ctx();
        let p = ctx.palette();
        let _ = collapsible(true).view(p, |t| t);
        let _ = collapsible(false).view(p, |t| t);
    }

    #[test]
    fn absent_key_uses_default_open() {
        let (_rt, ctx) = ctx();
        assert!(UiStateToggle::is_open(&ctx, "absent", true));
        assert!(!UiStateToggle::is_open(&ctx, "absent", false));
    }

    #[test]
    fn apply_writes_and_clears_the_key() {
        let (_rt, mut ctx) = ctx();
        let toggle = UiStateToggle {
            key: "section".into(),
            open: true,
        };
        UiStateToggle::apply(&mut ctx, &toggle, false);
        assert!(UiStateToggle::is_open(&ctx, "section", false));
        assert!(ctx.ui.ui_state.contains_key("section"));

        let back = UiStateToggle {
            key: "section".into(),
            open: false,
        };
        UiStateToggle::apply(&mut ctx, &back, false);
        assert!(!ctx.ui.ui_state.contains_key("section"));
    }
}
