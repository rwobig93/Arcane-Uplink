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
const FILL_PADDING_UNITS: f32 = 4.0;
const FILL_UNIT_SCALE: f32 = 10.0;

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
    fill: bool,
}

fn portion(units: f32) -> u16 {
    (units * FILL_UNIT_SCALE)
        .round()
        .clamp(1.0, f32::from(u16::MAX) - 1.0) as u16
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
            fill: false,
        }
    }

    /// Overrides the uniform tab width (default [`TAB_WIDTH`]); the indicator follows it.
    pub fn tab_width(mut self, width: f32) -> Self {
        self.tab_width = width.max(1.0);
        self
    }

    /// Spreads the tabs over the available width, each sized by its label length, so a long
    /// strip fits a narrow window without scrolling.
    pub fn fill_width(mut self) -> Self {
        self.fill = true;
        self
    }

    /// Relative width of every tab: pixels for uniform tabs, label-based units when filling.
    fn weights(&self) -> Vec<f32> {
        self.items
            .iter()
            .map(|item| {
                if self.fill {
                    item.label.chars().count() as f32 + FILL_PADDING_UNITS
                } else {
                    self.tab_width
                }
            })
            .collect()
    }

    /// Left offset and width of the indicator when it sits at fractional tab index `pos`, in the
    /// same unit as [`Self::weights`].
    fn indicator_span(&self, pos: f32) -> (f32, f32) {
        let weights = self.weights();
        let Some(last) = weights.len().checked_sub(1) else {
            return (0.0, 0.0);
        };
        let pos = pos.clamp(0.0, last as f32);
        let index = pos.floor() as usize;
        let fraction = pos - index as f32;
        let left = weights[..index].iter().sum::<f32>() + fraction * weights[index];
        let width = weights[index] + fraction * (weights[(index + 1).min(last)] - weights[index]);
        (left, width)
    }

    pub fn view(self, p: Palette, clock: &MotionClock) -> Element<'a, M> {
        let pos = self.state.indicator_position(clock);
        let weights = self.weights();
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
            .width(if self.fill {
                Length::FillPortion(portion(weights[i]))
            } else {
                Length::Fixed(self.tab_width)
            })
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
        let (left, width) = self.indicator_span(pos);
        let (left_length, width_length, rest_length) = if self.fill {
            let total: f32 = weights.iter().sum();
            (
                Length::FillPortion(portion(left)),
                Length::FillPortion(portion(width)),
                Length::FillPortion(portion((total - left - width).max(0.0))),
            )
        } else {
            (Length::Fixed(left), Length::Fixed(width), Length::Shrink)
        };
        let indicator = row![
            space().width(left_length),
            container(space())
                .width(width_length)
                .height(INDICATOR_HEIGHT)
                .style(move |_: &Theme| container::Style {
                    background: Some(Background::Color(p.accent)),
                    ..Default::default()
                }),
            space().width(rest_length),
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
        let list = items(&[false, false, false]);
        let default = Tabs::new(&list, &state, |i| i);
        assert_eq!(default.indicator_span(1.5), (1.5 * TAB_WIDTH, TAB_WIDTH));
        let narrow = Tabs::new(&list, &state, |i| i).tab_width(90.0);
        assert_eq!(narrow.indicator_span(2.0), (180.0, 90.0));
        let clamped = Tabs::new(&list, &state, |i| i).tab_width(-5.0);
        assert_eq!(clamped.indicator_span(2.0), (2.0, 1.0));
    }

    #[test]
    fn filled_tabs_size_the_indicator_by_label_length() {
        let state = TabsState::new(0);
        let list = vec![TabItem::new("OS"), TabItem::new("Notifications")];
        let tabs = Tabs::new(&list, &state, |i| i).fill_width();
        let short = 2.0 + FILL_PADDING_UNITS;
        let long = 13.0 + FILL_PADDING_UNITS;
        assert_eq!(tabs.indicator_span(0.0), (0.0, short));
        assert_eq!(tabs.indicator_span(1.0), (short, long));
        let (left, width) = tabs.indicator_span(0.5);
        assert_eq!(left, short / 2.0);
        assert_eq!(width, (short + long) / 2.0);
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
