use std::time::Duration;

use iced::Color;

use super::data::Series;
use crate::motion::{Animate, Animated, Easing, MotionClock};
use crate::theme::color::{lerp_color, with_alpha};
use crate::theme::Palette;

/// Colours a chart-family canvas needs, resolved from the live palette each frame so theme
/// cross-fades reach the plot too.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChartColors {
    pub grid: Color,
    pub axis_text: Color,
    pub crosshair: Color,
    pub tooltip_background: Color,
    pub tooltip_border: Color,
    pub tooltip_text: Color,
    pub brush: Color,
    pub track: Color,
    pub muted: Color,
    pub series: [Color; 6],
    tones: [Color; 7],
}

impl ChartColors {
    pub fn from_palette(p: &Palette) -> Self {
        Self {
            grid: with_alpha(p.text_muted, 0.18),
            axis_text: p.text_secondary,
            crosshair: with_alpha(p.text_secondary, 0.6),
            tooltip_background: with_alpha(p.panel, 0.96),
            tooltip_border: p.border_strong,
            tooltip_text: p.text,
            brush: with_alpha(p.accent, 0.18),
            track: with_alpha(p.text_muted, 0.22),
            muted: p.text_muted,
            series: [p.accent, p.accent2, p.success, p.warning, p.danger, p.info],
            tones: Tone::ALL.map(|tone| tone.color(p)),
        }
    }

    /// Theme rotation colour for the `index`th series.
    pub fn series_color(&self, index: usize) -> Color {
        self.series[index % self.series.len()]
    }

    /// Colour for a series: its explicit colour, else its tone, else the rotation slot.
    pub fn resolve(&self, series: &Series, index: usize) -> Color {
        series
            .color
            .or_else(|| series.tone.map(|tone| self.tones[tone.index()]))
            .unwrap_or_else(|| self.series_color(index))
    }
}

/// Semantic colour role resolved against the live palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tone {
    #[default]
    Accent,
    Accent2,
    Success,
    Warning,
    Danger,
    Info,
    Muted,
}

impl Tone {
    const ALL: [Self; 7] = [
        Self::Accent,
        Self::Accent2,
        Self::Success,
        Self::Warning,
        Self::Danger,
        Self::Info,
        Self::Muted,
    ];

    pub fn color(self, p: &Palette) -> Color {
        match self {
            Self::Accent => p.accent,
            Self::Accent2 => p.accent2,
            Self::Success => p.success,
            Self::Warning => p.warning,
            Self::Danger => p.danger,
            Self::Info => p.info,
            Self::Muted => p.text_muted,
        }
    }

    /// Success below `warn`, warning below `danger`, danger from there up.
    pub fn for_threshold(value: f32, warn: f32, danger: f32) -> Self {
        if value >= danger {
            Self::Danger
        } else if value >= warn {
            Self::Warning
        } else {
            Self::Success
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// Eased change between [`Tone`]s.
///
/// The starting colour is kept as weights over the tones rather than a resolved colour, so an
/// interrupted change continues from what is on screen and both ends still follow a theme
/// switch.
#[derive(Debug, Clone, Copy)]
pub struct AnimatedTone {
    from: [f32; 7],
    to: Tone,
    progress: Animated,
}

impl AnimatedTone {
    pub fn new(tone: Tone, duration: impl Into<Duration>, easing: Easing) -> Self {
        let mut from = [0.0; 7];
        from[tone.index()] = 1.0;
        Self {
            from,
            to: tone,
            progress: Animated::new(1.0, duration, easing),
        }
    }

    pub fn target(&self) -> Tone {
        self.to
    }

    fn weights(&self, clock: &MotionClock) -> [f32; 7] {
        let t = self.progress.value(clock);
        let mut weights = self.from.map(|w| w * (1.0 - t));
        weights[self.to.index()] += t;
        weights
    }

    pub fn set(&mut self, tone: Tone, clock: &MotionClock) {
        if tone == self.to {
            return;
        }
        self.from = self.weights(clock);
        self.to = tone;
        self.progress.snap(0.0, clock.now());
        self.progress.set(1.0, clock);
    }

    pub fn color(&self, palette: &Palette, clock: &MotionClock) -> Color {
        let weights = self.weights(clock);
        let mut out = Color::TRANSPARENT;
        for (tone, weight) in Tone::ALL.into_iter().zip(weights) {
            if weight == 0.0 {
                continue;
            }
            let c = tone.color(palette);
            out.r += c.r * weight;
            out.g += c.g * weight;
            out.b += c.b * weight;
            out.a += c.a * weight;
        }
        out
    }
}

impl Animate for AnimatedTone {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        super::easing::is_moving(&self.progress, clock)
    }
}

/// Mixes two colours; kept here so chart code reads without the theme module path.
pub(crate) fn mix(a: Color, b: Color, t: f32) -> Color {
    lerp_color(a, b, t.clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn tone_eases_and_follows_palette() {
        let t0 = Instant::now();
        let p = Palette::default();
        let mut tone = AnimatedTone::new(Tone::Success, Duration::from_millis(100), Easing::Linear);
        tone.set(Tone::Danger, &MotionClock::new(t0, false));
        let mid = tone.color(&p, &MotionClock::new(t0 + Duration::from_millis(50), false));
        let expected = mix(p.success, p.danger, 0.5);
        assert!((mid.r - expected.r).abs() < 1e-3 && (mid.g - expected.g).abs() < 1e-3);
        let end = MotionClock::new(t0 + Duration::from_millis(100), false);
        assert_eq!(tone.color(&p, &end), p.danger);
        assert!(!tone.is_animating(&end));
    }

    #[test]
    fn interrupted_tone_continues_from_screen() {
        let t0 = Instant::now();
        let p = Palette::default();
        let mut tone = AnimatedTone::new(Tone::Success, Duration::from_millis(100), Easing::Linear);
        tone.set(Tone::Danger, &MotionClock::new(t0, false));
        let at = MotionClock::new(t0 + Duration::from_millis(40), false);
        let before = tone.color(&p, &at);
        tone.set(Tone::Info, &at);
        let after = tone.color(&p, &at);
        assert!((before.r - after.r).abs() < 1e-4 && (before.b - after.b).abs() < 1e-4);
    }

    #[test]
    fn tone_snaps_when_reduced() {
        let p = Palette::default();
        let clock = MotionClock::new(Instant::now(), true);
        let mut tone = AnimatedTone::new(Tone::Success, Duration::from_millis(100), Easing::Linear);
        tone.set(Tone::Warning, &clock);
        assert_eq!(tone.color(&p, &clock), p.warning);
    }

    #[test]
    fn series_tone_follows_the_palette_at_draw_time() {
        let before = Palette::default();
        let after = Palette {
            success: Color::from_rgb(0.1, 0.2, 0.3),
            ..before
        };
        let toned = Series::new("a", vec![]).tone(Tone::Success);
        let explicit = Series::new("b", vec![])
            .color(Color::WHITE)
            .tone(Tone::Success);
        assert_eq!(
            ChartColors::from_palette(&before).resolve(&toned, 0),
            before.success
        );
        assert_eq!(
            ChartColors::from_palette(&after).resolve(&toned, 0),
            after.success
        );
        assert_eq!(
            ChartColors::from_palette(&after).resolve(&explicit, 0),
            Color::WHITE
        );
        let plain = Series::new("c", vec![]);
        assert_eq!(
            ChartColors::from_palette(&after).resolve(&plain, 1),
            after.accent2
        );
    }
}
