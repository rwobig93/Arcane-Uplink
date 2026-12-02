//! Tab strip with an eased underline indicator.
//!
//! Tabs have a uniform width so the indicator can sit at a fractional index while it slides.
//! Tabs are focus buttons, so Tab / Shift+Tab reach them and Enter or Space selects; arrow, Home
//! and End keys go through [`TabsState::navigate`], which the owner feeds from a key subscription.

use iced::keyboard::key::Named;
use iced::keyboard::Key;
use iced::widget::{button, column, container, row, space, text};
use iced::{Alignment, Background, Border, Element, Length, Theme};

use crate::kit::focus_button::focus_button;
use crate::motion::{Animate, Animated, Easing, MotionClock, MotionDuration};
use crate::theme::color::{lerp_color, with_alpha};
use crate::theme::Palette;

pub const TAB_WIDTH: f32 = 120.0;
const TAB_HEIGHT: f32 = 34.0;
const INDICATOR_HEIGHT: f32 = 2.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabItem {
    pub label: String,
    pub disabled: bool,
}

impl TabItem {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            disabled: false,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

/// Selected tab plus the eased indicator position; owned by the screen using the tabs.
#[derive(Debug, Clone, Copy)]
pub struct TabsState {
    selected: usize,
    indicator: Animated,
}

impl TabsState {
    pub fn new(selected: usize) -> Self {
        Self {
            selected,
            indicator: Animated::new(selected as f32, MotionDuration::Base, Easing::Standard),
        }
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn select(&mut self, index: usize, clock: &MotionClock) {
        self.selected = index;
        self.indicator.set(index as f32, clock);
    }

    /// Index the indicator is heading to; always the selected tab.
    pub fn indicator_target(&self) -> f32 {
        self.indicator.target()
    }

    pub fn indicator_position(&self, clock: &MotionClock) -> f32 {
        self.indicator.value(clock)
    }

    pub fn is_animating(&self, clock: &MotionClock) -> bool {
        self.indicator.is_animating(clock)
    }

    /// Tab to select for a key press: Left/Right step with wrap past disabled tabs, Home/End jump.
    pub fn navigate(&self, items: &[TabItem], key: &Key) -> Option<usize> {
        let Key::Named(named) = key else { return None };
        match named {
            Named::ArrowRight => step(items, self.selected, 1),
            Named::ArrowLeft => step(items, self.selected, -1),
            Named::Home => items.iter().position(|t| !t.disabled),
            Named::End => items.iter().rposition(|t| !t.disabled),
            _ => None,
        }
    }
}

fn step(items: &[TabItem], from: usize, delta: isize) -> Option<usize> {
    let n = items.len() as isize;
    (1..=n)
        .map(|k| (from as isize + delta * k).rem_euclid(n) as usize)
        .find(|&i| !items[i].disabled)
}

pub struct Tabs<'a, M> {
    items: &'a [TabItem],
    state: &'a TabsState,
    on_select: Box<dyn Fn(usize) -> M + 'a>,
    tab_width: f32,
}

impl<'a, M: Clone + 'a> Tabs<'a, M> {
    pub fn new(
        items: &'a [TabItem],
        state: &'a TabsState,
        on_select: impl Fn(usize) -> M + 'a,
    ) -> Self {
        Self {
            items,
            state,
            on_select: Box::new(on_select),
            tab_width: TAB_WIDTH,
        }
    }

    /// Overrides the uniform tab width (default [`TAB_WIDTH`]); the indicator follows it.
    pub fn tab_width(mut self, width: f32) -> Self {
        self.tab_width = width.max(1.0);
        self
    }

    /// Left offset of the indicator when it sits at fractional tab index `pos`.
    fn indicator_offset(&self, pos: f32) -> f32 {
        pos * self.tab_width
    }

    pub fn view(self, p: Palette, clock: &MotionClock) -> Element<'a, M> {
        let pos = self.state.indicator_position(clock);
        let mut tabs = row![];
        for (i, item) in self.items.iter().enumerate() {
            let weight = (1.0 - (pos - i as f32).abs()).clamp(0.0, 1.0);
            let color = if item.disabled {
                with_alpha(p.text_muted, 0.5)
            } else {
                lerp_color(p.text_secondary, p.accent, weight)
            };
            let tab = focus_button(
                p,
                text(item.label.clone())
                    .size(14)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Alignment::Center)
                    .align_y(Alignment::Center)
                    .color(color),
            )
            .width(self.tab_width)
            .height(TAB_HEIGHT)
            .padding([0, 4])
            .ring_radius(6.0)
            .style(move |_: &Theme, status| button::Style {
                background: Some(Background::Color(with_alpha(
                    p.accent,
                    if status == button::Status::Hovered {
                        0.1
                    } else {
                        0.0
                    },
                ))),
                text_color: color,
                border: Border {
                    radius: 6.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            })
            .on_press_maybe((!item.disabled).then(|| (self.on_select)(i)));
            tabs = tabs.push(tab);
        }
        let indicator = row![
            space().width(self.indicator_offset(pos)),
            container(space())
                .width(self.tab_width)
                .height(INDICATOR_HEIGHT)
                .style(move |_: &Theme| container::Style {
                    background: Some(Background::Color(p.accent)),
                    ..Default::default()
                }),
        ];
        column![tabs, indicator].into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn items(disabled: &[bool]) -> Vec<TabItem> {
        disabled
            .iter()
            .map(|&d| TabItem::new("t").disabled(d))
            .collect()
    }

    #[test]
    fn indicator_targets_the_selected_index() {
        let t0 = Instant::now();
        let mut state = TabsState::new(0);
        state.select(2, &MotionClock::new(t0, false));
        assert_eq!(state.selected(), 2);
        assert_eq!(state.indicator_target(), 2.0);
        let mid =
            state.indicator_position(&MotionClock::new(t0 + Duration::from_millis(60), false));
        assert!(mid > 0.0 && mid < 2.0);
        assert_eq!(
            state.indicator_position(&MotionClock::new(t0 + Duration::from_millis(400), false)),
            2.0
        );
    }

    #[test]
    fn reduced_motion_snaps_the_indicator() {
        let clock = MotionClock::new(Instant::now(), true);
        let mut state = TabsState::new(0);
        state.select(3, &clock);
        assert_eq!(state.indicator_position(&clock), 3.0);
        assert!(!state.is_animating(&clock));
    }

    #[test]
    fn arrows_wrap_and_skip_disabled_tabs() {
        let list = items(&[false, true, false]);
        let right = Key::Named(Named::ArrowRight);
        let left = Key::Named(Named::ArrowLeft);
        assert_eq!(TabsState::new(0).navigate(&list, &right), Some(2));
        assert_eq!(TabsState::new(2).navigate(&list, &right), Some(0));
        assert_eq!(TabsState::new(0).navigate(&list, &left), Some(2));
        assert_eq!(
            TabsState::new(0).navigate(&list, &Key::Named(Named::End)),
            Some(2)
        );
        assert_eq!(
            TabsState::new(2).navigate(&list, &Key::Named(Named::Home)),
            Some(0)
        );
        assert_eq!(
            TabsState::new(0).navigate(&list, &Key::Named(Named::Enter)),
            None
        );
    }

    #[test]
    fn indicator_offset_scales_with_tab_width() {
        let state = TabsState::new(0);
        let list = items(&[false, false]);
        let default = Tabs::new(&list, &state, |i| i);
        assert_eq!(default.indicator_offset(1.5), 1.5 * TAB_WIDTH);
        let narrow = Tabs::new(&list, &state, |i| i).tab_width(90.0);
        assert_eq!(narrow.indicator_offset(2.0), 180.0);
        let clamped = Tabs::new(&list, &state, |i| i).tab_width(-5.0);
        assert_eq!(clamped.indicator_offset(2.0), 2.0);
    }

    #[test]
    fn all_disabled_yields_no_target() {
        let list = items(&[true, true]);
        assert_eq!(
            TabsState::new(0).navigate(&list, &Key::Named(Named::ArrowRight)),
            None
        );
    }
}
