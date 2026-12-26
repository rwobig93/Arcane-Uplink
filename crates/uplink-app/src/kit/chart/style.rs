use std::cell::Cell;
use std::time::Duration;

use iced::Color;

use super::data::Series;
use crate::kit::oklab::{self, Oklch};
use crate::motion::{Animate, Animated, Easing, MotionClock};
use crate::theme::color::{lerp_color, with_alpha};
use crate::theme::glass::contrast_ratio;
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
    extended: [Color; EXTENDED_LEN],
    tones: [Color; 7],
}

/// Smallest OKLab distance between any two of the [`RoleColors`].
const MIN_ROLE_DISTANCE: f32 = 0.12;
/// Smallest OKLab distance of a generated series colour from the role colours.
const MIN_EXTENDED_DISTANCE: f32 = 0.08;
/// Smallest contrast of a moved role colour against the raised surface.
const MIN_ROLE_CONTRAST: f32 = 3.0;

/// The six theme roles that colour series and categories, pushed apart where a theme makes two
/// of them look alike.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoleColors {
    pub accent: Color,
    pub accent2: Color,
    pub success: Color,
    pub warning: Color,
    pub danger: Color,
    pub info: Color,
}

impl RoleColors {
    /// The distinct colours for `p`; the last palette's answer is kept, so repeated calls while
    /// drawing do not search again.
    pub fn of(p: &Palette) -> Self {
        thread_local! {
            static LAST: Cell<Option<(RoleColors, Color, RoleColors)>> = const { Cell::new(None) };
        }
        let roles = Self {
            accent: p.accent,
            accent2: p.accent2,
            success: p.success,
            warning: p.warning,
            danger: p.danger,
            info: p.info,
        };
        match LAST.get() {
            Some((from, surface, to)) if from == roles && surface == p.raised => to,
            _ => {
                let to = roles.separated(p.raised);
                LAST.set(Some((roles, p.raised, to)));
                to
            }
        }
    }

    /// Series order.
    pub fn series(self) -> [Color; 6] {
        [
            self.accent,
            self.accent2,
            self.success,
            self.warning,
            self.danger,
            self.info,
        ]
    }

    /// Keeps every role that is already distinct from those ahead of it in precedence (accent,
    /// danger, warning, info, accent2, success) and moves the others.
    fn separated(mut self, surface: Color) -> Self {
        let slots = [
            &mut self.accent,
            &mut self.danger,
            &mut self.warning,
            &mut self.info,
            &mut self.accent2,
            &mut self.success,
        ];
        let mut taken: Vec<Color> = Vec::with_capacity(slots.len());
        let mut close = Vec::new();
        for (index, slot) in slots.iter().enumerate() {
            if nearest(**slot, &taken) >= MIN_ROLE_DISTANCE {
                taken.push(**slot);
            } else {
                close.push(index);
            }
        }
        for index in close {
            let moved = moved_apart(*slots[index], &taken, surface);
            *slots[index] = moved;
            taken.push(moved);
        }
        self
    }
}

fn nearest(color: Color, others: &[Color]) -> f32 {
    others
        .iter()
        .map(|&other| oklab::distance(color, other))
        .fold(f32::INFINITY, f32::min)
}

/// The first colour near `color` that stands apart from `taken` and reads on `surface`: hue is
/// turned first, then lightness changed, then a greyish colour given more chroma. Without one,
/// the candidate furthest from `taken`.
fn moved_apart(color: Color, taken: &[Color], surface: Color) -> Color {
    const LIGHTNESS_STEPS: [f32; 11] = [0.0, -0.1, 0.1, -0.2, 0.2, -0.3, 0.3, -0.4, 0.4, -0.5, 0.5];
    let base = Oklch::from_color(color);
    let mut best = (color, 0.0);
    for chroma in [base.c, base.c.max(0.14)] {
        for lighten in LIGHTNESS_STEPS {
            for turn in 0..=12 {
                for side in [1.0, -1.0] {
                    let candidate = Oklch {
                        l: (base.l + lighten).clamp(0.0, 1.0),
                        c: chroma,
                        h: base.h + side * (turn as f32 * 15.0_f32).to_radians(),
                    }
                    .to_color();
                    let apart = nearest(candidate, taken);
                    let reads = contrast_ratio(candidate, surface) >= MIN_ROLE_CONTRAST;
                    if apart >= MIN_ROLE_DISTANCE && reads {
                        return candidate;
                    }
                    if reads && apart > best.1 {
                        best = (candidate, apart);
                    }
                }
            }
        }
    }
    best.0
}

/// Colours generated beyond the six theme slots before the sequence wraps.
const EXTENDED_LEN: usize = 32;

/// Hue step between consecutive extended colours; the golden angle keeps neighbours apart for
/// any series count.
const HUE_STEP: f32 = 137.507_77;

/// Lightness levels cycled through so colours with close hues still differ.
const LIGHTNESS: [f32; 5] = [0.55, 0.4, 0.7, 0.85, 0.3];

fn rgb_to_hsl(c: Color) -> (f32, f32, f32) {
    let max = c.r.max(c.g).max(c.b);
    let min = c.r.min(c.g).min(c.b);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d < 1e-6 {
        return (0.0, 0.0, l);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == c.r {
        ((c.g - c.b) / d).rem_euclid(6.0)
    } else if max == c.g {
        (c.b - c.r) / d + 2.0
    } else {
        (c.r - c.g) / d + 4.0
    };
    (h * 60.0, s, l)
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> Color {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = match (h.rem_euclid(360.0) / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    Color::from_rgb(r + m, g + m, b + m)
}

/// Hue-rotated colours derived from the accent, passing over any that would look like one of the
/// role colours ahead of them.
fn extended_palette(accent: Color, roles: [Color; 6]) -> [Color; EXTENDED_LEN] {
    let (hue, sat, _) = rgb_to_hsl(accent);
    let sat = sat.clamp(0.55, 0.85);
    let mut step = 0;
    std::array::from_fn(|_| loop {
        let color = hsl_to_rgb(
            hue + HUE_STEP * step as f32,
            sat,
            LIGHTNESS[step % LIGHTNESS.len()],
        );
        step += 1;
        // The bound ends the search for a theme whose roles crowd the whole sequence.
        if nearest(color, &roles) >= MIN_EXTENDED_DISTANCE || step >= 4 * EXTENDED_LEN {
            break color;
        }
    })
}

impl ChartColors {
    pub fn from_palette(p: &Palette) -> Self {
        let series = RoleColors::of(p).series();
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
            series,
            extended: extended_palette(p.accent, series),
            tones: Tone::ALL.map(|tone| tone.color(p)),
        }
    }

    /// Colour for the `index`th series: the six theme colours first, then hue-rotated accent
    /// colours that wrap with a tone shift.
    pub fn series_color(&self, index: usize) -> Color {
        let Some(extra) = index.checked_sub(self.series.len()) else {
            return self.series[index];
        };
        let color = self.extended[extra % EXTENDED_LEN];
        match extra / EXTENDED_LEN {
            0 => color,
            round if round % 2 == 1 => mix(color, Color::WHITE, 0.3),
            _ => mix(color, Color::BLACK, 0.3),
        }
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
    use crate::theme::registry::ThemeRegistry;

    #[test]
    fn series_palette_stays_distinct_up_to_32_series() {
        let colors = ChartColors::from_palette(&Palette::default());
        for n in 1..=32 {
            let picked: Vec<Color> = (0..n).map(|i| colors.series_color(i)).collect();
            for (i, a) in picked.iter().enumerate() {
                for b in &picked[i + 1..] {
                    let d =
                        ((a.r - b.r).powi(2) + (a.g - b.g).powi(2) + (a.b - b.b).powi(2)).sqrt();
                    assert!(d > 0.08, "colours too close for {n} series: {d}");
                }
            }
        }
    }

    #[test]
    fn theme_slots_come_first_and_wrapped_rounds_shift_tone() {
        let p = Palette::default();
        let colors = ChartColors::from_palette(&p);
        let roles = RoleColors::of(&p);
        for (index, role) in roles.series().into_iter().enumerate() {
            assert_eq!(colors.series_color(index), role);
        }
        assert_eq!(colors.series_color(0), p.accent);
        assert_eq!(colors.series_color(4), p.danger);
        assert_ne!(colors.series_color(5), p.info, "too close to the accent");
        assert_ne!(
            colors.series_color(6),
            colors.series_color(6 + EXTENDED_LEN)
        );
    }

    fn assert_apart(colors: [Color; 6], theme: &str) {
        for (i, &a) in colors.iter().enumerate() {
            let d = nearest(a, &colors[i + 1..]);
            assert!(d >= MIN_ROLE_DISTANCE, "{theme}: {d} from slot {i}");
        }
    }

    #[test]
    fn every_builtin_theme_has_six_distinct_readable_role_colours() {
        for theme in ThemeRegistry::builtin().all() {
            let p = theme.palette;
            let colors = RoleColors::of(&p);
            assert_apart(colors.series(), &theme.id);
            for color in colors.series() {
                let ratio = contrast_ratio(color, with_alpha(p.raised, 1.0));
                assert!(ratio >= MIN_ROLE_CONTRAST, "{}: {ratio}", theme.id);
            }
            assert_eq!(colors.accent, p.accent, "{}", theme.id);
            if oklab::distance(p.accent, p.danger) >= MIN_ROLE_DISTANCE {
                assert_eq!(colors.danger, p.danger, "{}", theme.id);
            }
        }
    }

    #[test]
    fn equal_roles_still_give_six_colours() {
        for role in [Color::WHITE, Color::from_rgb8(63, 208, 255)] {
            let p = Palette {
                accent: role,
                accent2: role,
                success: role,
                warning: role,
                danger: role,
                info: role,
                ..Palette::default()
            };
            let colors = RoleColors::of(&p);
            assert_eq!(colors.accent, role);
            assert_apart(colors.series(), "equal roles");
            assert_eq!(colors, RoleColors::of(&p), "deterministic");
        }
    }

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
