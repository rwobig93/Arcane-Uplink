//! Layout-preserving loading placeholder with a soft pulse.

use std::time::Duration;

use iced::widget::{column, container, row, space};
use iced::{Background, Border, Element, Length, Theme};

use super::spinner::{loop_phase, pulse_level};
use crate::motion::MotionClock;
use crate::theme::color::with_alpha;
use crate::theme::Palette;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Shape {
    Block { width: Length, height: f32 },
    Text { lines: usize },
    Chart { height: f32 },
}

#[derive(Debug, Clone, Copy)]
pub struct Skeleton {
    shape: Shape,
}

impl Skeleton {
    const PERIOD: Duration = Duration::from_millis(1400);

    pub fn block(width: impl Into<Length>, height: f32) -> Self {
        Self {
            shape: Shape::Block {
                width: width.into(),
                height,
            },
        }
    }

    /// A stack of text lines; the last one is shorter so it does not read as a justified block.
    pub fn text(lines: usize) -> Self {
        Self {
            shape: Shape::Text {
                lines: lines.max(1),
            },
        }
    }

    pub fn chart(height: f32) -> Self {
        Self {
            shape: Shape::Chart { height },
        }
    }

    /// Fill alpha for the current pulse position; steady under reduced motion.
    pub fn alpha(clock: &MotionClock) -> f32 {
        if clock.reduced() {
            return 0.16;
        }
        0.09 + 0.14 * pulse_level(loop_phase(clock, Self::PERIOD))
    }

    pub fn view<'a, M: 'a>(self, p: Palette, clock: &MotionClock) -> Element<'a, M> {
        let color = with_alpha(p.text_secondary, Self::alpha(clock));
        let bar = move |width: Length, height: f32, radius: f32| {
            container(space().width(Length::Fill).height(Length::Fill))
                .width(width)
                .height(height)
                .style(move |_: &Theme| container::Style {
                    background: Some(Background::Color(color)),
                    border: Border {
                        radius: radius.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                })
        };
        match self.shape {
            Shape::Block { width, height } => bar(width, height, 6.0).into(),
            Shape::Chart { height } => bar(Length::Fill, height, 8.0).into(),
            Shape::Text { lines } => column(
                (0..lines)
                    .map(|i| {
                        if i + 1 == lines && lines > 1 {
                            row![
                                bar(Length::FillPortion(3), 12.0, 4.0),
                                space().width(Length::FillPortion(2))
                            ]
                            .into()
                        } else {
                            Element::from(bar(Length::Fill, 12.0, 4.0))
                        }
                    })
                    .collect::<Vec<Element<'a, M>>>(),
            )
            .spacing(8)
            .into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn reduced_motion_uses_a_steady_fill() {
        let t0 = Instant::now();
        let a = Skeleton::alpha(&MotionClock::new(t0, true));
        let b = Skeleton::alpha(&MotionClock::new(t0 + Duration::from_secs(1), true));
        assert_eq!(a, b);
    }

    #[test]
    fn pulse_stays_translucent() {
        let clock = MotionClock::new(Instant::now() + Duration::from_millis(700), false);
        assert!((0.09..=0.23).contains(&Skeleton::alpha(&clock)));
    }
}
