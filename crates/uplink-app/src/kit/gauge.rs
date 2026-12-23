//! Ring gauge for a 0-100 reading with an eased sweep and status colour.

use std::f32::consts::{FRAC_PI_2, TAU};
use std::time::Instant;

use iced::alignment::Vertical;
use iced::mouse::Cursor;
use iced::widget::canvas::{
    self, path::Arc, Action, Event, Frame, Geometry, LineCap, Path, Stroke, Text,
};
use iced::widget::text::Alignment as TextAlign;
use iced::widget::Canvas;
use iced::{Color, Element, Point, Radians, Rectangle, Renderer, Theme};

use crate::kit::chart::{is_moving, AnimatedTone, ChartColors, KeyedCache, Tone};
use crate::motion::{
    Animate, Animated, Easing, FramePace, MotionClock, MotionDuration, PacedFrame,
};
use crate::theme::color::{lerp_color, with_alpha};
use crate::theme::Palette;

const EASING: Easing = Easing::EaseOutCubic;

#[derive(Debug, Clone, PartialEq)]
struct GaugeKey {
    moving: Option<Instant>,
    value: f32,
    color: Color,
    track: Color,
    text: Color,
    muted: Color,
    label: Option<String>,
    loading: bool,
    thickness: f32,
}

/// Owned gauge state: the eased reading, its tone and an optional colour shown instead of the
/// tone.
#[derive(Debug)]
pub struct GaugeState {
    value: Animated,
    tone: AnimatedTone,
    /// The last colour set with [`GaugeState::set_color`]; kept while it fades back to the tone.
    custom: Color,
    /// How much of `custom` shows over the tone, 0 to 1.
    custom_weight: Animated,
    cache: KeyedCache<GaugeKey>,
    duration: MotionDuration,
    easing: Easing,
}

impl GaugeState {
    pub fn new(value: f32, tone: Tone) -> Self {
        Self::with_motion(value, tone, MotionDuration::Gauge, EASING)
    }

    /// A gauge that eases over `duration` with `easing` instead of the default sweep.
    pub fn with_motion(value: f32, tone: Tone, duration: MotionDuration, easing: Easing) -> Self {
        Self {
            value: Animated::new(value.clamp(0.0, 100.0), duration, easing),
            tone: AnimatedTone::new(tone, duration, easing),
            custom: Color::TRANSPARENT,
            custom_weight: Animated::new(0.0, duration, easing),
            cache: KeyedCache::default(),
            duration,
            easing,
        }
    }

    /// Starts showing `color` instead of the tone; `None` shows the tone.
    pub fn with_color(mut self, color: Option<Color>) -> Self {
        if let Some(color) = color {
            self.custom = color;
        }
        let weight = if color.is_some() { 1.0 } else { 0.0 };
        self.custom_weight = Animated::new(weight, self.duration, self.easing);
        self
    }

    /// Eases to `color` shown instead of the tone, or back to the tone for `None`. A different
    /// colour replaces the current one at once.
    pub fn set_color(&mut self, color: Option<Color>, clock: &MotionClock) {
        match color {
            Some(color) => {
                self.custom = color;
                self.custom_weight.set(1.0, clock);
            }
            None => self.custom_weight.set(0.0, clock),
        }
    }

    /// The ring colour on screen now.
    pub fn color(&self, palette: &Palette, clock: &MotionClock) -> Color {
        let tone = self.tone.color(palette, clock);
        match self.custom_weight.value(clock) {
            w if w <= 0.0 => tone,
            w if w >= 1.0 => self.custom,
            w => lerp_color(tone, self.custom, w),
        }
    }

    /// Eases to `value` (clamped to 0-100) and `tone` over 500 ms; reduced motion snaps.
    pub fn set(&mut self, value: f32, tone: Tone, clock: &MotionClock) {
        let value = if value.is_finite() {
            value.clamp(0.0, 100.0)
        } else {
            0.0
        };
        self.value.set(value, clock);
        self.tone.set(tone, clock);
    }

    pub fn target(&self) -> f32 {
        self.value.target()
    }

    pub fn value(&self, clock: &MotionClock) -> f32 {
        self.value.value(clock)
    }

    pub fn view(&self, clock: &MotionClock, palette: &Palette) -> Gauge<'_> {
        Gauge {
            state: self,
            clock: *clock,
            palette: *palette,
            size: 120.0,
            thickness: 10.0,
            label: None,
            loading: false,
            pace: None,
        }
    }
}

impl Animate for GaugeState {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        is_moving(&self.value, clock)
            || self.tone.is_animating(clock)
            || is_moving(&self.custom_weight, clock)
    }
}

/// Canvas view of a [`GaugeState`].
pub struct Gauge<'a> {
    state: &'a GaugeState,
    clock: MotionClock,
    palette: Palette,
    size: f32,
    thickness: f32,
    label: Option<String>,
    loading: bool,
    pace: Option<FramePace>,
}

impl Gauge<'_> {
    pub fn size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }

    pub fn thickness(mut self, thickness: f32) -> Self {
        self.thickness = thickness;
        self
    }

    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Shows the track, a dash and the label while no reading is available.
    pub fn loading(mut self, loading: bool) -> Self {
        self.loading = loading;
        self
    }

    /// Eases by redrawing its own window at `pace` instead of waiting for app frames.
    pub fn paced(mut self, pace: Option<FramePace>) -> Self {
        self.pace = pace;
        self
    }

    fn key(&self, clock: &MotionClock) -> GaugeKey {
        let colors = ChartColors::from_palette(&self.palette);
        GaugeKey {
            moving: self.state.is_animating(clock).then(|| clock.now()),
            value: self.state.value(clock),
            color: self.state.color(&self.palette, clock),
            track: colors.track,
            text: self.palette.text,
            muted: self.palette.text_secondary,
            label: self.label.clone(),
            loading: self.loading,
            thickness: self.thickness,
        }
    }

    fn paint(frame: &mut Frame, key: &GaugeKey) {
        let size = frame.size();
        let center = frame.center();
        let radius = ((size.width.min(size.height) - key.thickness) / 2.0).max(1.0);
        let track = Path::circle(center, radius);
        frame.stroke(
            &track,
            Stroke::default()
                .with_color(key.track)
                .with_width(key.thickness),
        );
        let fraction = if key.loading { 0.0 } else { key.value / 100.0 };
        if fraction > 0.0005 {
            let start = -FRAC_PI_2;
            let arc = Path::new(|b| {
                b.arc(Arc {
                    center,
                    radius,
                    start_angle: Radians(start),
                    end_angle: Radians(start + TAU * fraction.min(1.0)),
                });
            });
            frame.stroke(
                &arc,
                Stroke::default()
                    .with_color(with_alpha(key.color, key.color.a * 0.25))
                    .with_width(key.thickness + 6.0)
                    .with_line_cap(LineCap::Round),
            );
            frame.stroke(
                &arc,
                Stroke::default()
                    .with_color(key.color)
                    .with_width(key.thickness)
                    .with_line_cap(LineCap::Round),
            );
        }
        let value_size = (size.height * 0.24).max(10.0);
        let value_y = if key.label.is_some() {
            center.y - value_size * 0.3
        } else {
            center.y
        };
        frame.fill_text(Text {
            content: if key.loading {
                "-".to_owned()
            } else {
                format!("{}", key.value.round() as i32)
            },
            position: Point::new(center.x, value_y),
            color: key.text,
            size: value_size.into(),
            align_x: TextAlign::Center,
            align_y: Vertical::Center,
            ..Text::default()
        });
        if let Some(label) = &key.label {
            frame.fill_text(Text {
                content: label.clone(),
                position: Point::new(center.x, value_y + value_size * 0.75),
                color: key.muted,
                size: (value_size * 0.45).max(9.0).into(),
                align_x: TextAlign::Center,
                align_y: Vertical::Center,
                ..Text::default()
            });
        }
    }
}

impl<M> canvas::Program<M> for Gauge<'_> {
    type State = PacedFrame;

    fn update(
        &self,
        state: &mut PacedFrame,
        event: &Event,
        _bounds: Rectangle,
        _cursor: Cursor,
    ) -> Option<Action<M>> {
        state.on_event(self.pace, event, &self.clock, |clock| {
            self.state.is_animating(clock)
        })
    }

    fn draw(
        &self,
        state: &PacedFrame,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: Cursor,
    ) -> Vec<Geometry> {
        let key = self.key(&state.clock(&self.clock));
        let paint_key = key.clone();
        vec![self
            .state
            .cache
            .draw(renderer, bounds.size(), key, |f| Self::paint(f, &paint_key))]
    }
}

impl<'a, M: 'a> From<Gauge<'a>> for Element<'a, M> {
    fn from(gauge: Gauge<'a>) -> Self {
        let size = gauge.size;
        Canvas::new(gauge).width(size).height(size).into()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn gauge_eases_over_500ms_and_snaps_when_reduced() {
        let t0 = Instant::now();
        let mut g = GaugeState::new(0.0, Tone::Success);
        g.set(80.0, Tone::Danger, &MotionClock::new(t0, false));
        let mid = MotionClock::new(t0 + Duration::from_millis(250), false);
        assert!(g.value(&mid) > 0.0 && g.value(&mid) < 80.0);
        assert!(g.is_animating(&mid));
        let end = MotionClock::new(t0 + Duration::from_millis(500), false);
        assert_eq!(g.value(&end), 80.0);
        assert!(!g.is_animating(&end));

        let reduced = MotionClock::new(t0, true);
        g.set(12.0, Tone::Success, &reduced);
        assert_eq!(g.value(&reduced), 12.0);
    }

    #[test]
    fn gauge_clamps_and_rejects_non_finite() {
        let clock = MotionClock::new(Instant::now(), true);
        let mut g = GaugeState::new(0.0, Tone::Info);
        g.set(140.0, Tone::Info, &clock);
        assert_eq!(g.target(), 100.0);
        g.set(f32::NAN, Tone::Info, &clock);
        assert_eq!(g.target(), 0.0);
    }

    #[test]
    fn a_set_color_replaces_the_tone_until_cleared() {
        let p = Palette::default();
        let custom = Color::from_rgb8(255, 136, 0);
        let clock = MotionClock::new(Instant::now(), true);
        let mut g = GaugeState::new(40.0, Tone::Success);
        assert_eq!(g.color(&p, &clock), p.success);
        g.set_color(Some(custom), &clock);
        assert_eq!(g.color(&p, &clock), custom);
        g.set(40.0, Tone::Danger, &clock);
        assert_eq!(g.color(&p, &clock), custom);
        g.set_color(None, &clock);
        assert_eq!(g.color(&p, &clock), p.danger);
        let started = GaugeState::new(40.0, Tone::Success).with_color(Some(custom));
        assert_eq!(started.color(&p, &clock), custom);
    }

    #[test]
    fn a_color_change_eases_from_the_tone() {
        let p = Palette::default();
        let custom = Color::from_rgb8(255, 136, 0);
        let t0 = Instant::now();
        let mut g = GaugeState::new(40.0, Tone::Success);
        g.set_color(Some(custom), &MotionClock::new(t0, false));
        let mid = MotionClock::new(t0 + Duration::from_millis(250), false);
        assert!(g.is_animating(&mid));
        assert_ne!(g.color(&p, &mid), custom);
        assert_ne!(g.color(&p, &mid), p.success);
        let end = MotionClock::new(t0 + Duration::from_millis(500), false);
        assert_eq!(g.color(&p, &end), custom);
        assert!(!g.is_animating(&end));
    }

    #[test]
    fn a_paced_gauge_redraws_its_window_only_while_it_moves() {
        let t0 = Instant::now();
        let mut g = GaugeState::new(0.0, Tone::Success);
        g.set(80.0, Tone::Danger, &MotionClock::new(t0, false));
        let clock = MotionClock::new(t0, false);
        let pace = FramePace::new(Duration::from_millis(66));
        let gauge = g.view(&clock, &Palette::default()).paced(Some(pace));
        let mut frame = PacedFrame::default();
        let redraw = |gauge: &Gauge<'_>, frame: &mut PacedFrame, at: Instant| {
            let event = Event::Window(iced::window::Event::RedrawRequested(at));
            let bounds = Rectangle::with_size(iced::Size::new(68.0, 68.0));
            canvas::Program::<()>::update(gauge, frame, &event, bounds, Cursor::Unavailable)
                .map(|action| action.into_inner().1)
        };

        let mid = t0 + Duration::from_millis(100);
        assert_eq!(
            redraw(&gauge, &mut frame, mid),
            Some(iced::window::RedrawRequest::At(mid + pace.interval()))
        );
        assert_eq!(
            redraw(&gauge, &mut frame, t0 + Duration::from_millis(500)),
            None
        );
        let unpaced = g.view(&clock, &Palette::default());
        assert_eq!(redraw(&unpaced, &mut PacedFrame::default(), mid), None);
    }
}
