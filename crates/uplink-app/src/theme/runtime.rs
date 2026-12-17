//! Active theme plus the cross-fade between the previous and current palette.

use std::time::{Duration, Instant};

use iced::Theme;

use super::palette::Palette;
use super::registry::ThemeRegistry;
use super::spec::ThemeSpec;
use super::style::set_glow_intensity;

/// Symmetric ease so the halfway point of the fade is the halfway colour.
fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[derive(Debug, Clone)]
pub struct ThemeRuntime {
    registry: ThemeRegistry,
    current: ThemeSpec,
    from: Palette,
    started: Instant,
    duration: Duration,
    reduced_motion: bool,
}

impl ThemeRuntime {
    pub fn new(registry: ThemeRegistry, id: &str, now: Instant) -> Self {
        let current = registry.get(id).clone();
        set_glow_intensity(current.effects.intensity);
        Self {
            from: current.palette,
            registry,
            current,
            started: now,
            duration: Duration::ZERO,
            reduced_motion: false,
        }
    }

    pub fn registry(&self) -> &ThemeRegistry {
        &self.registry
    }

    pub fn spec(&self) -> &ThemeSpec {
        &self.current
    }

    pub fn id(&self) -> &str {
        &self.current.id
    }

    pub fn set_reduced_motion(&mut self, reduced: bool) {
        self.reduced_motion = reduced;
    }

    /// Switches to `id` (Glass when unknown), fading from whatever is on screen at `now`.
    pub fn select(&mut self, id: &str, now: Instant) {
        let next = self.registry.get(id).clone();
        self.retarget(next, now);
    }

    /// Swaps in a reloaded registry, re-resolving the active theme so edits fade in live.
    pub fn replace_registry(&mut self, registry: ThemeRegistry, now: Instant) {
        let next = registry.get(&self.current.id).clone();
        self.registry = registry;
        if next != self.current {
            self.retarget(next, now);
        }
    }

    fn retarget(&mut self, next: ThemeSpec, now: Instant) {
        self.from = self.palette(now);
        self.duration = if self.reduced_motion {
            Duration::ZERO
        } else {
            Duration::from_millis(u64::from(next.motion.transition_ms))
        };
        set_glow_intensity(next.effects.intensity);
        self.current = next;
        self.started = now;
    }

    /// Fade progress in 0..=1 after easing.
    pub fn mix(&self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            return 1.0;
        }
        let elapsed = now.saturating_duration_since(self.started);
        smoothstep(elapsed.as_secs_f32() / self.duration.as_secs_f32())
    }

    pub fn palette(&self, now: Instant) -> Palette {
        self.from.lerp(&self.current.palette, self.mix(now))
    }

    pub fn is_animating(&self, now: Instant) -> bool {
        !self.duration.is_zero() && now.saturating_duration_since(self.started) < self.duration
    }

    pub fn iced_theme(&self, now: Instant) -> Theme {
        self.palette(now).to_theme()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::color::{lerp_color, parse_hex};

    fn runtime_with_two() -> (ThemeRuntime, Instant) {
        let mut registry = ThemeRegistry::builtin();
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "uplink-theme-rt-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("t.json"),
            r##"{"id":"t","extends":"glass","palette":{"accent":"#000000"},"motion":{"transition_ms":400}}"##,
        )
        .unwrap();
        let report = crate::theme::loader::ThemeLoader::new(&dir).load(&registry);
        let _ = std::fs::remove_dir_all(&dir);
        registry.set_custom(report);
        let t0 = Instant::now();
        (ThemeRuntime::new(registry, "glass", t0), t0)
    }

    #[test]
    fn cross_fade_hits_old_mid_new() {
        let (mut rt, t0) = runtime_with_two();
        let old = rt.registry().get("glass").palette.accent;
        let new = parse_hex("#000000").unwrap();
        assert_eq!(rt.palette(t0).accent, old);
        rt.select("t", t0);
        assert_eq!(rt.palette(t0).accent, old);
        let mid = rt.palette(t0 + Duration::from_millis(200)).accent;
        let expect = lerp_color(old, new, 0.5);
        assert!(
            (mid.r - expect.r).abs() < 1e-5 && (mid.b - expect.b).abs() < 1e-5,
            "{mid:?} {expect:?} {:?}",
            rt.registry().errors()
        );
        assert!(rt.is_animating(t0 + Duration::from_millis(200)));
        let end = t0 + Duration::from_millis(400);
        assert_eq!(rt.palette(end).accent, new);
        assert!(!rt.is_animating(end));
    }

    #[test]
    fn interrupted_fade_continues_from_the_visible_colour() {
        let (mut rt, t0) = runtime_with_two();
        rt.select("t", t0);
        let at = t0 + Duration::from_millis(200);
        let visible = rt.palette(at);
        rt.select("glass", at);
        assert_eq!(rt.palette(at), visible);
    }

    #[test]
    fn reduced_motion_switches_instantly() {
        let (mut rt, t0) = runtime_with_two();
        rt.set_reduced_motion(true);
        rt.select("t", t0);
        assert_eq!(rt.palette(t0).accent, parse_hex("#000000").unwrap());
        assert!(!rt.is_animating(t0));
    }

    #[test]
    fn unknown_id_selects_glass() {
        let (mut rt, t0) = runtime_with_two();
        rt.select("t", t0);
        rt.select("missing", t0);
        assert_eq!(rt.id(), "glass");
    }
}
