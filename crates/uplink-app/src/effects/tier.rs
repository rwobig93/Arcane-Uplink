//! Effects quality tiers and the controller that steps them down under load.
//!
//! The signal is the achieved scene frame rate relative to the tier's target:
//! a frame that costs more than its budget delays the next one, so a sustained
//! shortfall means the scene is overrunning. Thresholds mirror the original
//! 45/60 and 55/60 fps hysteresis band as ratios so they hold for any target.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::config::EffectsTier;
use crate::platform::renderer::Backend;

/// Achieved/target ratio below which a downgrade starts being considered.
pub const DOWNGRADE_RATIO: f32 = 0.75;
/// Must stay below [`DOWNGRADE_RATIO`] for this long before stepping down.
pub const DOWNGRADE_SUSTAIN: Duration = Duration::from_secs(3);
/// Achieved/target ratio at or above which an upgrade starts being considered.
pub const UPGRADE_RATIO: f32 = 0.92;
/// Must stay at or above [`UPGRADE_RATIO`] for this long before stepping up.
pub const UPGRADE_SUSTAIN: Duration = Duration::from_secs(15);
/// Upper bound for the upgrade window after repeated downgrades. A full window
/// with no overrun also resets the back-off to [`UPGRADE_SUSTAIN`].
pub const MAX_UPGRADE_SUSTAIN: Duration = Duration::from_secs(240);
/// Longest single park; the back-off beyond it only delays upgrades.
pub const MAX_PARK: Duration = Duration::from_secs(60);
/// How often the frame meter feeds the controller.
pub const SAMPLE_PERIOD: Duration = Duration::from_secs(1);
/// A gap this long between frames is a pause (hidden, covered, debugger), not load.
pub const RESUME_GAP: Duration = Duration::from_millis(1500);
/// A frame gap above this many intervals, and above [`STALL_GAP_FLOOR`], is a
/// UI-thread stall rather than scene cost.
pub const STALL_GAP_FRAMES: u32 = 3;
/// Lower bound of the stall gap.
pub const STALL_GAP_FLOOR: Duration = Duration::from_millis(300);

/// The frame gap above which the sampler discards its window as a stall.
pub fn stall_gap(interval: Duration) -> Duration {
    (interval * STALL_GAP_FRAMES).max(STALL_GAP_FLOOR)
}

/// Animated scene quality. Scenes may lower density at [`Quality::Low`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Quality {
    Low,
    High,
}

impl Quality {
    /// Target scene frame rate.
    pub const fn fps(self) -> u32 {
        match self {
            Self::Low => 10,
            Self::High => 30,
        }
    }

    /// Time between scene frames at this quality.
    pub fn interval(self) -> Duration {
        Duration::from_secs(1) / self.fps()
    }

    fn lower(self) -> Self {
        Self::Low
    }

    fn higher(self) -> Self {
        Self::High
    }
}

/// What the user setting allows on this renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TierPolicy {
    /// Scenes show their static frame only.
    Off,
    /// Scenes animate, starting at and never automatically exceeding `ceiling`.
    Adaptive { ceiling: Quality },
}

impl TierPolicy {
    /// `Auto` is High on wgpu and Low on tiny-skia, where every scene frame
    /// is rasterised on the CPU.
    pub fn resolve(setting: EffectsTier, backend: Backend) -> Self {
        let ceiling = match setting {
            EffectsTier::Off => return Self::Off,
            EffectsTier::Low => Quality::Low,
            EffectsTier::High => Quality::High,
            EffectsTier::Auto => match backend {
                Backend::Wgpu { .. } => Quality::High,
                Backend::TinySkia => Quality::Low,
            },
        };
        Self::Adaptive { ceiling }
    }

    /// The quality static frames are drawn at, and the controller's ceiling.
    pub fn ceiling(self) -> Quality {
        match self {
            Self::Off => Quality::Low,
            Self::Adaptive { ceiling } => ceiling,
        }
    }
}

/// Hysteresis switch between qualities driven by achieved/target frame-rate samples.
#[derive(Debug, Clone)]
pub struct TierController {
    quality: Quality,
    ceiling: Quality,
    below_since: Option<Instant>,
    above_since: Option<Instant>,
    off_since: Option<Instant>,
    upgrade_sustain: Duration,
    last_overrun: Option<Instant>,
}

impl TierController {
    pub fn new(start: Quality, ceiling: Quality) -> Self {
        Self {
            quality: start.min(ceiling),
            ceiling,
            below_since: None,
            above_since: None,
            off_since: None,
            upgrade_sustain: UPGRADE_SUSTAIN,
            last_overrun: None,
        }
    }

    pub fn quality(&self) -> Quality {
        self.quality
    }

    pub fn ceiling(&self) -> Quality {
        self.ceiling
    }

    /// The window high samples must hold for before the next upgrade.
    pub fn upgrade_sustain(&self) -> Duration {
        self.upgrade_sustain
    }

    /// Feeds one achieved/target ratio (cadence about [`SAMPLE_PERIOD`]) and
    /// returns the possibly changed quality.
    pub fn record_sample(&mut self, ratio: f32, now: Instant) -> Quality {
        if self.is_off() {
            return self.quality;
        }
        self.decay_back_off(now);
        if ratio < DOWNGRADE_RATIO {
            self.above_since = None;
            let since = *self.below_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= DOWNGRADE_SUSTAIN {
                if self.quality > Quality::Low {
                    self.quality = self.quality.lower();
                } else {
                    // Even the floor rate overruns: stop drawing scene frames.
                    self.off_since = Some(now);
                }
                self.below_since = None;
                // Each overrun makes the next recovery attempt wait longer, so a
                // machine that cannot hold the ceiling does not flap between tiers.
                self.upgrade_sustain = (self.upgrade_sustain * 2).min(MAX_UPGRADE_SUSTAIN);
                self.last_overrun = Some(now);
            }
            return self.quality;
        }

        self.below_since = None;
        if ratio >= UPGRADE_RATIO {
            let since = *self.above_since.get_or_insert(now);
            if self.quality < self.ceiling
                && now.saturating_duration_since(since) >= self.upgrade_sustain
            {
                self.quality = self.quality.higher();
                self.above_since = None;
            }
        } else {
            // Between the thresholds neither streak progresses.
            self.above_since = None;
        }
        self.quality
    }

    /// True while the scene is parked below [`Quality::Low`] because even the
    /// floor rate overran; scenes show their static frame.
    pub fn is_off(&self) -> bool {
        self.off_since.is_some()
    }

    /// Without this the back-off would stay at its maximum for the rest of the
    /// session after a few load spikes.
    fn decay_back_off(&mut self, now: Instant) {
        let healthy = self
            .last_overrun
            .is_some_and(|at| now.saturating_duration_since(at) >= MAX_UPGRADE_SUSTAIN);
        if !healthy {
            return;
        }
        self.last_overrun = None;
        if self.upgrade_sustain != UPGRADE_SUSTAIN {
            tracing::info!(
                from_s = self.upgrade_sustain.as_secs(),
                to_s = UPGRADE_SUSTAIN.as_secs(),
                "effects back-off reset after a period without overruns"
            );
            self.upgrade_sustain = UPGRADE_SUSTAIN;
        }
    }

    /// When a parked scene may try again: the back-off window, capped at [`MAX_PARK`].
    pub fn retry_at(&self) -> Option<Instant> {
        self.off_since
            .map(|since| since + self.upgrade_sustain.min(MAX_PARK))
    }

    /// Leaves the parked state once the back-off has elapsed. Returns whether it did.
    pub fn retry(&mut self, now: Instant) -> bool {
        if self.retry_at().is_some_and(|at| now >= at) {
            self.off_since = None;
            self.below_since = None;
            self.above_since = None;
            return true;
        }
        false
    }

    /// Pins quality and ceiling (user changed the setting), clearing streaks and back-off.
    pub fn reset(&mut self, ceiling: Quality) {
        *self = Self::new(ceiling, ceiling);
    }
}

/// Rolling one-second frame counter fed with the instants scene frames were drawn.
///
/// An isolated gap above [`stall_gap`] means the UI thread was busy with other
/// work, so the window holding it is discarded instead of read as overload. Gaps
/// that keep coming for [`DOWNGRADE_SUSTAIN`] are counted again: a scene whose
/// every frame takes that long is overrunning.
#[derive(Debug, Clone, Default)]
pub struct FrameSampler {
    frames: VecDeque<Instant>,
    since: Option<Instant>,
    /// Start of the current unbroken run of stall gaps.
    stalled_since: Option<Instant>,
}

impl FrameSampler {
    /// Records a frame drawn at `at` while frames are scheduled every `interval`.
    pub fn record(&mut self, at: Instant, interval: Duration) {
        let last = self.frames.back().copied();
        let gap = last.map(|last| at.saturating_duration_since(last));
        match (last, gap) {
            (_, Some(gap)) if gap >= RESUME_GAP => self.reset(),
            (Some(last), Some(gap)) if gap > stall_gap(interval) => {
                let since = *self.stalled_since.get_or_insert(last);
                if at.saturating_duration_since(since) < DOWNGRADE_SUSTAIN {
                    self.frames.clear();
                    self.since = None;
                }
            }
            _ => self.stalled_since = None,
        }
        self.since.get_or_insert(at);
        self.frames.push_back(at);
        while self
            .frames
            .front()
            .is_some_and(|first| at.saturating_duration_since(*first) >= SAMPLE_PERIOD)
        {
            self.frames.pop_front();
        }
    }

    /// Frames drawn in the trailing second, once a full second has been observed.
    pub fn fps(&self, now: Instant) -> Option<f32> {
        let since = self.since?;
        if now.saturating_duration_since(since) < SAMPLE_PERIOD {
            return None;
        }
        let recent = self
            .frames
            .iter()
            .filter(|at| now.saturating_duration_since(**at) < SAMPLE_PERIOD)
            .count();
        Some(recent as f32)
    }

    pub fn reset(&mut self) {
        self.frames.clear();
        self.since = None;
        self.stalled_since = None;
    }
}

/// Sampler plus controller: records drawn frames and adjusts quality once per sample period.
#[derive(Debug, Clone)]
pub struct FrameMeter {
    sampler: FrameSampler,
    controller: TierController,
    last_sample: Option<Instant>,
}

impl FrameMeter {
    pub fn new(ceiling: Quality) -> Self {
        Self {
            sampler: FrameSampler::default(),
            controller: TierController::new(ceiling, ceiling),
            last_sample: None,
        }
    }

    pub fn quality(&self) -> Quality {
        self.controller.quality()
    }

    pub fn controller(&self) -> &TierController {
        &self.controller
    }

    /// Records a drawn scene frame and returns the quality for the next one.
    pub fn record_frame(&mut self, at: Instant) -> Quality {
        self.sampler.record(at, self.quality().interval());
        let due = self
            .last_sample
            .is_none_or(|last| at.saturating_duration_since(last) >= SAMPLE_PERIOD);
        if !due {
            return self.quality();
        }
        let Some(fps) = self.sampler.fps(at) else {
            return self.quality();
        };
        self.last_sample = Some(at);
        let before = self.quality();
        let was_off = self.controller.is_off();
        let after = self.controller.record_sample(fps / before.fps() as f32, at);
        if after != before {
            tracing::info!(
                from = ?before,
                to = ?after,
                fps,
                target = before.fps(),
                "effects quality changed"
            );
        } else if !was_off && self.controller.is_off() {
            tracing::info!(
                fps,
                target = before.fps(),
                park_s = self
                    .retry_at()
                    .map(|retry| retry.saturating_duration_since(at).as_secs()),
                back_off_s = self.controller.upgrade_sustain().as_secs(),
                "effects scene parked: the floor rate overran"
            );
        }
        if after != before || self.controller.is_off() {
            // Frames counted at the old rate say nothing about the new one.
            self.sampler.reset();
            self.last_sample = None;
        }
        after
    }

    /// True while scene frames are suspended after an overrun at the floor rate.
    pub fn is_off(&self) -> bool {
        self.controller.is_off()
    }

    /// When suspended frames may resume.
    pub fn retry_at(&self) -> Option<Instant> {
        self.controller.retry_at()
    }

    /// Resumes suspended frames once the back-off has elapsed, with fresh sampling.
    pub fn retry(&mut self, now: Instant) -> bool {
        let resumed = self.controller.retry(now);
        if resumed {
            tracing::info!(
                quality = ?self.quality(),
                "effects scene resumed after its park"
            );
            self.restart();
        }
        resumed
    }

    /// Drops collected frames, keeping the current quality (scene paused or restarted).
    pub fn restart(&mut self) {
        self.sampler.reset();
        self.last_sample = None;
    }

    /// Starts over at `ceiling` (the user changed the tier setting).
    pub fn reset(&mut self, ceiling: Quality) {
        self.controller.reset(ceiling);
        self.restart();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Monotonic test clock so cases read as a sequence of advances.
    struct Clock(Instant);

    impl Clock {
        fn new() -> Self {
            Self(Instant::now())
        }

        fn advance(&mut self, by: Duration) -> Instant {
            self.0 += by;
            self.0
        }
    }

    const MS: Duration = Duration::from_millis(1);
    const LOW: f32 = 0.5;
    const HIGH: f32 = 1.0;
    const BAND: f32 = 0.85;

    #[test]
    fn starts_at_the_tier_passed_to_the_constructor() {
        let controller = TierController::new(Quality::Low, Quality::High);
        assert_eq!(controller.quality(), Quality::Low);
    }

    #[test]
    fn brief_dip_shorter_than_the_sustain_window_does_not_downgrade() {
        let mut controller = TierController::new(Quality::High, Quality::High);
        let mut clock = Clock::new();
        controller.record_sample(LOW, clock.advance(1000 * MS));
        controller.record_sample(LOW, clock.advance(1000 * MS));
        let tier = controller.record_sample(HIGH, clock.advance(500 * MS));
        assert_eq!(tier, Quality::High);
    }

    #[test]
    fn downgrades_one_tier_after_sustained_overrun() {
        let mut controller = TierController::new(Quality::High, Quality::High);
        let mut clock = Clock::new();
        controller.record_sample(LOW, clock.advance(Duration::ZERO));
        controller.record_sample(LOW, clock.advance(DOWNGRADE_SUSTAIN - MS));
        assert_eq!(controller.quality(), Quality::High);
        assert_eq!(
            controller.record_sample(LOW, clock.advance(2 * MS)),
            Quality::Low
        );
    }

    #[test]
    fn continuous_overrun_starts_a_new_window_and_stops_at_the_floor() {
        let mut controller = TierController::new(Quality::High, Quality::High);
        let mut clock = Clock::new();
        controller.record_sample(LOW, clock.advance(Duration::ZERO));
        controller.record_sample(LOW, clock.advance(DOWNGRADE_SUSTAIN + MS));
        assert_eq!(controller.quality(), Quality::Low);
        controller.record_sample(LOW, clock.advance(MS));
        controller.record_sample(LOW, clock.advance(DOWNGRADE_SUSTAIN + MS));
        assert_eq!(controller.quality(), Quality::Low);
    }

    #[test]
    fn never_downgrades_below_low() {
        let mut controller = TierController::new(Quality::Low, Quality::High);
        let mut clock = Clock::new();
        controller.record_sample(0.1, clock.advance(Duration::ZERO));
        let tier = controller.record_sample(0.1, clock.advance(DOWNGRADE_SUSTAIN * 2));
        assert_eq!(tier, Quality::Low);
    }

    #[test]
    fn sustained_overrun_at_low_parks_the_scene_and_recovers_after_the_back_off() {
        let mut controller = TierController::new(Quality::Low, Quality::High);
        let mut clock = Clock::new();
        controller.record_sample(LOW, clock.advance(Duration::ZERO));
        assert!(!controller.is_off());
        let parked_at = clock.advance(DOWNGRADE_SUSTAIN);
        controller.record_sample(LOW, parked_at);
        assert!(controller.is_off());
        assert_eq!(controller.quality(), Quality::Low);
        assert_eq!(controller.retry_at(), Some(parked_at + UPGRADE_SUSTAIN * 2));

        // Samples are ignored while parked, and early retries do nothing.
        controller.record_sample(HIGH, clock.advance(MS));
        assert!(!controller.retry(clock.advance(UPGRADE_SUSTAIN)));
        assert!(controller.is_off());

        assert!(controller.retry(parked_at + UPGRADE_SUSTAIN * 2));
        assert!(!controller.is_off());
        // A new overrun needs a full window again, then parks for longer.
        controller.record_sample(LOW, clock.advance(UPGRADE_SUSTAIN * 2));
        assert!(!controller.is_off());
        let again = clock.advance(DOWNGRADE_SUSTAIN);
        controller.record_sample(LOW, again);
        assert_eq!(controller.retry_at(), Some(again + UPGRADE_SUSTAIN * 4));
    }

    #[test]
    fn meter_parks_when_frames_arrive_at_half_the_floor_rate() {
        let mut meter = FrameMeter::new(Quality::Low);
        let mut clock = Clock::new();
        let half_rate = Quality::Low.interval() * 2;
        for _ in 0..(10 * 5) {
            meter.record_frame(clock.advance(half_rate));
            if meter.is_off() {
                break;
            }
        }
        assert!(meter.is_off());
        let at = meter.retry_at().unwrap();
        assert!(!meter.retry(at - MS));
        assert!(meter.retry(at));
        assert!(!meter.is_off());
    }

    #[test]
    fn reset_clears_the_parked_state() {
        let mut controller = TierController::new(Quality::Low, Quality::Low);
        let mut clock = Clock::new();
        controller.record_sample(LOW, clock.advance(Duration::ZERO));
        controller.record_sample(LOW, clock.advance(DOWNGRADE_SUSTAIN));
        assert!(controller.is_off());
        controller.reset(Quality::Low);
        assert!(!controller.is_off());
    }

    #[test]
    fn upgrades_only_after_the_longer_upgrade_window() {
        let mut controller = TierController::new(Quality::Low, Quality::High);
        let mut clock = Clock::new();
        controller.record_sample(HIGH, clock.advance(Duration::ZERO));
        controller.record_sample(HIGH, clock.advance(UPGRADE_SUSTAIN - MS));
        assert_eq!(controller.quality(), Quality::Low);
        assert_eq!(
            controller.record_sample(HIGH, clock.advance(2 * MS)),
            Quality::High
        );
    }

    #[test]
    fn a_dip_into_the_hysteresis_band_resets_the_upgrade_streak() {
        let mut controller = TierController::new(Quality::Low, Quality::High);
        let mut clock = Clock::new();
        controller.record_sample(HIGH, clock.advance(Duration::ZERO));
        controller.record_sample(HIGH, clock.advance(UPGRADE_SUSTAIN - 100 * MS));
        controller.record_sample(BAND, clock.advance(10 * MS));
        controller.record_sample(HIGH, clock.advance(UPGRADE_SUSTAIN - 10 * MS));
        assert_eq!(controller.quality(), Quality::Low);
    }

    #[test]
    fn never_upgrades_above_the_user_ceiling() {
        let mut at_high = TierController::new(Quality::High, Quality::High);
        let mut clock = Clock::new();
        at_high.record_sample(2.0, clock.advance(Duration::ZERO));
        assert_eq!(
            at_high.record_sample(2.0, clock.advance(UPGRADE_SUSTAIN * 2)),
            Quality::High
        );

        let mut pinned_low = TierController::new(Quality::Low, Quality::Low);
        pinned_low.record_sample(HIGH, clock.advance(Duration::ZERO));
        assert_eq!(
            pinned_low.record_sample(HIGH, clock.advance(UPGRADE_SUSTAIN * 2)),
            Quality::Low
        );
    }

    #[test]
    fn reset_pins_the_tier_and_clears_streaks() {
        let mut controller = TierController::new(Quality::High, Quality::High);
        let mut clock = Clock::new();
        controller.record_sample(LOW, clock.advance(Duration::ZERO));
        controller.reset(Quality::Low);
        assert_eq!(controller.quality(), Quality::Low);
        assert_eq!(
            controller.record_sample(LOW, clock.advance(MS)),
            Quality::Low
        );

        let mut controller = TierController::new(Quality::High, Quality::High);
        controller.record_sample(LOW, clock.advance(Duration::ZERO));
        controller.reset(Quality::High);
        // The low streak was cleared, so a full new window is needed.
        controller.record_sample(LOW, clock.advance(DOWNGRADE_SUSTAIN - MS));
        assert_eq!(controller.quality(), Quality::High);
    }

    #[test]
    fn each_downgrade_doubles_the_next_upgrade_window() {
        let mut controller = TierController::new(Quality::High, Quality::High);
        let mut clock = Clock::new();
        controller.record_sample(LOW, clock.advance(Duration::ZERO));
        controller.record_sample(LOW, clock.advance(DOWNGRADE_SUSTAIN));
        assert_eq!(controller.quality(), Quality::Low);
        assert_eq!(controller.upgrade_sustain(), UPGRADE_SUSTAIN * 2);

        controller.record_sample(HIGH, clock.advance(MS));
        controller.record_sample(HIGH, clock.advance(UPGRADE_SUSTAIN + MS));
        assert_eq!(controller.quality(), Quality::Low);
        controller.record_sample(HIGH, clock.advance(UPGRADE_SUSTAIN));
        assert_eq!(controller.quality(), Quality::High);

        for _ in 0..8 {
            controller.record_sample(LOW, clock.advance(MS));
            controller.record_sample(LOW, clock.advance(DOWNGRADE_SUSTAIN));
            assert_eq!(controller.quality(), Quality::Low);
            controller.quality = Quality::High;
        }
        assert_eq!(controller.upgrade_sustain(), MAX_UPGRADE_SUSTAIN);
    }

    #[test]
    fn auto_policy_follows_the_backend() {
        assert_eq!(
            TierPolicy::resolve(EffectsTier::Auto, Backend::Wgpu { low_power: true }),
            TierPolicy::Adaptive {
                ceiling: Quality::High
            }
        );
        assert_eq!(
            TierPolicy::resolve(EffectsTier::Auto, Backend::TinySkia),
            TierPolicy::Adaptive {
                ceiling: Quality::Low
            }
        );
        assert_eq!(
            TierPolicy::resolve(EffectsTier::High, Backend::TinySkia),
            TierPolicy::Adaptive {
                ceiling: Quality::High
            }
        );
        assert_eq!(
            TierPolicy::resolve(EffectsTier::Off, Backend::Wgpu { low_power: true }),
            TierPolicy::Off
        );
    }

    #[test]
    fn intervals_match_the_tier_rates() {
        assert_eq!(Quality::High.interval(), Duration::from_nanos(33_333_333));
        assert_eq!(Quality::Low.interval(), Duration::from_millis(100));
    }

    #[test]
    fn sampler_needs_a_full_second_and_counts_the_trailing_window() {
        let mut sampler = FrameSampler::default();
        let mut clock = Clock::new();
        sampler.record(clock.advance(Duration::ZERO), Quality::Low.interval());
        for _ in 0..9 {
            sampler.record(clock.advance(100 * MS), Quality::Low.interval());
        }
        assert_eq!(sampler.fps(clock.0), None);
        let at = clock.advance(100 * MS);
        sampler.record(at, Quality::Low.interval());
        assert_eq!(sampler.fps(at), Some(10.0));
    }

    #[test]
    fn sampler_treats_a_long_gap_as_a_resume() {
        let mut sampler = FrameSampler::default();
        let mut clock = Clock::new();
        for _ in 0..20 {
            sampler.record(clock.advance(100 * MS), Quality::Low.interval());
        }
        let at = clock.advance(RESUME_GAP);
        sampler.record(at, Quality::Low.interval());
        assert_eq!(sampler.fps(at), None);
    }

    #[test]
    fn meter_steps_down_when_frames_arrive_at_half_rate() {
        let mut meter = FrameMeter::new(Quality::High);
        let mut clock = Clock::new();
        let half_rate = Quality::High.interval() * 2;
        let mut quality = meter.quality();
        for _ in 0..(6 * 15) {
            quality = meter.record_frame(clock.advance(half_rate));
            if quality == Quality::Low {
                break;
            }
        }
        assert_eq!(quality, Quality::Low);
    }

    #[test]
    fn meter_holds_quality_at_full_rate() {
        let mut meter = FrameMeter::new(Quality::High);
        let mut clock = Clock::new();
        for _ in 0..(30 * 10) {
            meter.record_frame(clock.advance(Quality::High.interval()));
        }
        assert_eq!(meter.quality(), Quality::High);
    }

    /// A controller at Low whose back-off reached [`MAX_UPGRADE_SUSTAIN`]; the
    /// last overrun happened at the clock's current time.
    fn escalated(clock: &mut Clock) -> TierController {
        let mut controller = TierController::new(Quality::High, Quality::High);
        for _ in 0..8 {
            controller.quality = Quality::High;
            controller.record_sample(LOW, clock.advance(MS));
            controller.record_sample(LOW, clock.advance(DOWNGRADE_SUSTAIN));
        }
        assert_eq!(controller.quality(), Quality::Low);
        assert_eq!(controller.upgrade_sustain(), MAX_UPGRADE_SUSTAIN);
        controller
    }

    #[test]
    fn back_off_decays_after_a_healthy_period() {
        let mut clock = Clock::new();
        let mut controller = escalated(&mut clock);
        let last_overrun = clock.0;
        // Samples in the hysteresis band neither overrun nor upgrade.
        controller.record_sample(BAND, clock.advance(MAX_UPGRADE_SUSTAIN - MS));
        assert_eq!(controller.upgrade_sustain(), MAX_UPGRADE_SUSTAIN);
        controller.record_sample(BAND, last_overrun + MAX_UPGRADE_SUSTAIN);
        assert_eq!(controller.upgrade_sustain(), UPGRADE_SUSTAIN);

        // Recovery is quick again, and the next overrun doubles from the base.
        controller.record_sample(HIGH, clock.advance(MS));
        controller.record_sample(HIGH, clock.advance(UPGRADE_SUSTAIN));
        assert_eq!(controller.quality(), Quality::High);
        controller.record_sample(LOW, clock.advance(MS));
        controller.record_sample(LOW, clock.advance(DOWNGRADE_SUSTAIN));
        assert_eq!(controller.upgrade_sustain(), UPGRADE_SUSTAIN * 2);
    }

    #[test]
    fn back_off_holds_while_overruns_keep_coming() {
        let mut clock = Clock::new();
        let mut controller = escalated(&mut clock);
        controller.record_sample(BAND, clock.advance(MAX_UPGRADE_SUSTAIN / 2));
        controller.quality = Quality::High;
        controller.record_sample(LOW, clock.advance(MS));
        controller.record_sample(LOW, clock.advance(DOWNGRADE_SUSTAIN));
        // A full window has passed since the first overrun but not since the latest.
        controller.record_sample(BAND, clock.advance(MAX_UPGRADE_SUSTAIN / 2 + MS));
        assert_eq!(controller.upgrade_sustain(), MAX_UPGRADE_SUSTAIN);
    }

    #[test]
    fn a_single_park_never_exceeds_the_cap() {
        let mut clock = Clock::new();
        let mut controller = escalated(&mut clock);
        controller.record_sample(LOW, clock.advance(MS));
        let parked_at = clock.advance(DOWNGRADE_SUSTAIN);
        controller.record_sample(LOW, parked_at);
        assert!(controller.is_off());
        assert_eq!(controller.upgrade_sustain(), MAX_UPGRADE_SUSTAIN);
        assert_eq!(controller.retry_at(), Some(parked_at + MAX_PARK));
        assert!(!controller.retry(parked_at + MAX_PARK - MS));
        assert!(controller.retry(parked_at + MAX_PARK));
    }

    #[test]
    fn a_long_gap_resets_sampling_instead_of_counting_as_overrun() {
        let mut meter = FrameMeter::new(Quality::Low);
        let mut clock = Clock::new();
        let interval = Quality::Low.interval();
        let stall = stall_gap(interval) + 100 * MS;
        // Six frames on time, then a stall: 7 frames a second, below the
        // downgrade ratio if the stalls were counted.
        for _ in 0..60 {
            for _ in 0..6 {
                meter.record_frame(clock.advance(interval));
            }
            meter.record_frame(clock.advance(stall));
            assert!(!meter.is_off());
        }
        assert_eq!(meter.quality(), Quality::Low);
    }

    #[test]
    fn sustained_long_gaps_still_count_as_overrun() {
        let mut meter = FrameMeter::new(Quality::Low);
        let mut clock = Clock::new();
        let slow = stall_gap(Quality::Low.interval()) + 100 * MS;
        for _ in 0..60 {
            meter.record_frame(clock.advance(slow));
            if meter.is_off() {
                break;
            }
        }
        assert!(meter.is_off(), "every frame this slow is scene cost");
    }

    #[test]
    fn stall_gap_scales_with_the_interval_above_its_floor() {
        assert_eq!(stall_gap(Quality::High.interval()), STALL_GAP_FLOOR);
        assert_eq!(stall_gap(Quality::Low.interval()), STALL_GAP_FLOOR);
        assert_eq!(
            stall_gap(Duration::from_millis(250)),
            Duration::from_millis(750)
        );
    }
}
