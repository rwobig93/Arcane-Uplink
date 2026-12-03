//! Collapsible sidebar with an eased width, a sliding selection indicator and per-entry hover.

use iced::widget::{column, container, mouse_area, row, space, stack, text};
use iced::{Alignment, Element, Length};

use super::ctx::{AppCtx, ViewCtx};
use super::routing::{self, ROUTES};
use super::Message as ShellMessage;
use crate::features::Route;
use crate::kit::badge::{Badge, Tone};
use crate::kit::focus_button::focus_button;
use crate::kit::icon::Icon;
use crate::kit::tooltip::{Position as TooltipPosition, Tooltip};
use crate::motion::{Animate, Animated, AnimatedVec, Easing, MotionClock, MotionDuration};

const ITEM_HEIGHT: f32 = 40.0;
const ITEM_GAP: f32 = 4.0;
const EXPANDED_WIDTH: f32 = 220.0;
const COLLAPSED_WIDTH: f32 = 64.0;
/// Below this width the entries switch to their icon-only form.
const LABEL_THRESHOLD: f32 = 150.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Message {
    Toggle,
    HoverEnter(usize),
    HoverExit(usize),
}

#[derive(Debug)]
pub struct SidebarState {
    width: Animated,
    indicator: Animated,
    hover: AnimatedVec,
    hover_targets: [f32; ROUTES.len()],
}

fn indicator_offset(route: Route) -> f32 {
    routing::index(route) as f32 * (ITEM_HEIGHT + ITEM_GAP)
}

fn width_for(collapsed: bool) -> f32 {
    if collapsed {
        COLLAPSED_WIDTH
    } else {
        EXPANDED_WIDTH
    }
}

impl SidebarState {
    pub fn new(ctx: &AppCtx) -> Self {
        let now = ctx.clock.now();
        let mut width = Animated::new(0.0, MotionDuration::Base, Easing::Standard);
        width.snap(width_for(ctx.ui.sidebar_collapsed), now);
        let mut indicator = Animated::new(0.0, MotionDuration::Base, Easing::Standard);
        indicator.snap(indicator_offset(ctx.route), now);
        let mut hover = AnimatedVec::new(MotionDuration::Fast, Easing::Standard);
        hover.set(&[0.0; ROUTES.len()], &ctx.clock);
        Self {
            width,
            indicator,
            hover,
            hover_targets: [0.0; ROUTES.len()],
        }
    }

    pub fn set_route(&mut self, route: Route, clock: &MotionClock) {
        self.indicator.set(indicator_offset(route), clock);
    }

    pub fn set_collapsed(&mut self, collapsed: bool, clock: &MotionClock) {
        self.width.set(width_for(collapsed), clock);
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) {
        match message {
            Message::Toggle => {
                let collapsed = !ctx.ui.sidebar_collapsed;
                ctx.update_config(|config| config.sidebar_collapsed = collapsed);
            }
            Message::HoverEnter(index) => self.set_hover(index, 1.0, &ctx.clock),
            Message::HoverExit(index) => self.set_hover(index, 0.0, &ctx.clock),
        }
    }

    fn set_hover(&mut self, index: usize, target: f32, clock: &MotionClock) {
        if let Some(slot) = self.hover_targets.get_mut(index) {
            *slot = target;
            self.hover.set(&self.hover_targets, clock);
        }
    }

    pub fn is_animating(&self, clock: &MotionClock) -> bool {
        self.width.is_animating(clock)
            || self.indicator.is_animating(clock)
            || self.hover.is_animating(clock)
    }

    pub fn view<'a>(
        &'a self,
        ctx: &ViewCtx,
        footer: Element<'a, ShellMessage>,
    ) -> Element<'a, ShellMessage> {
        let p = ctx.palette;
        let width = self.width.value(ctx.clock);
        let compact = width < LABEL_THRESHOLD;
        let hover = self.hover.values(ctx.clock);

        let items = ROUTES.iter().enumerate().map(|(index, route)| {
            let label = routing::label(*route);
            let amount = hover.get(index).copied().unwrap_or(0.0);
            let icon = routing::icon(*route).view(18.0, p.text);
            let content: Element<'a, ShellMessage> = if compact {
                container(icon)
                    .center_x(Length::Fill)
                    .center_y(Length::Fill)
                    .into()
            } else {
                let mut line = row![icon, text(label).size(14).width(Length::Fill)]
                    .spacing(12)
                    .height(Length::Fill)
                    .align_y(Alignment::Center);
                if *route == Route::Events && ctx.sidebar.events_unread > 0 {
                    line = line.push(
                        Badge::new(unread_label(ctx.sidebar.events_unread))
                            .tone(Tone::Danger)
                            .view(p),
                    );
                }
                line.into()
            };
            let entry = focus_button(p, content)
                .width(Length::Fill)
                .height(ITEM_HEIGHT)
                .padding([0, 12])
                .style(p.nav_item(amount))
                .ring_radius(8.0)
                .on_press(ShellMessage::Navigate(*route));
            let hovered: Element<'a, ShellMessage> = mouse_area(entry)
                .on_enter(ShellMessage::Sidebar(Message::HoverEnter(index)))
                .on_exit(ShellMessage::Sidebar(Message::HoverExit(index)))
                .into();
            match routing::tooltip(*route, ctx.sidebar.events_unread, compact) {
                Some(tip) => Tooltip::new(hovered, tip)
                    .position(TooltipPosition::Right)
                    .view(p),
                None => hovered,
            }
        });
        let entries = column(items).spacing(ITEM_GAP).width(Length::Fill);

        let indicator = column![
            space().height(self.indicator.value(ctx.clock)),
            container(space())
                .width(Length::Fill)
                .height(ITEM_HEIGHT)
                .style(p.selection()),
        ];

        let toggle = focus_button(
            p,
            if ctx.config.sidebar_collapsed {
                Icon::ChevronsRight
            } else {
                Icon::ChevronsLeft
            }
            .view(16.0, p.text),
        )
        .padding([2, 10])
        .style(p.button(crate::theme::ButtonKind::Ghost))
        .on_press(ShellMessage::Sidebar(Message::Toggle));

        container(
            column![
                container(toggle).align_right(Length::Fill),
                // The entries are the base layer so the stack takes their height; the
                // indicator column only grows as tall as the selected entry.
                stack![entries].push_under(indicator),
                space().height(Length::Fill),
                footer,
            ]
            .spacing(10),
        )
        .width(width)
        .height(Length::Fill)
        .padding(10)
        .style(p.sidebar())
        .into()
    }
}

/// Counts above nine collapse to "9+".
pub fn unread_label(count: u32) -> String {
    if count > 9 {
        "9+".to_owned()
    } else {
        count.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unread_badge_caps_at_nine_plus() {
        assert_eq!(unread_label(1), "1");
        assert_eq!(unread_label(9), "9");
        assert_eq!(unread_label(10), "9+");
    }

    #[test]
    fn indicator_follows_sidebar_order() {
        assert_eq!(indicator_offset(Route::Overview), 0.0);
        assert_eq!(indicator_offset(Route::Resources), ITEM_HEIGHT + ITEM_GAP);
    }
}
