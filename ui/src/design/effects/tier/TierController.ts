import { nextHigherTier, nextLowerTier, type EffectsTier } from "./types";

/** Rolling-median FPS below which a downgrade starts being considered. */
export const DOWNGRADE_FPS_THRESHOLD = 45;
/** Must stay below `DOWNGRADE_FPS_THRESHOLD` for this long before downgrading. */
export const DOWNGRADE_SUSTAIN_MS = 3_000;
/** Rolling-median FPS at/above which an upgrade starts being considered. */
export const UPGRADE_FPS_THRESHOLD = 55;
/** Must stay at/above `UPGRADE_FPS_THRESHOLD` for this long before upgrading (hysteresis - avoids flapping). */
export const UPGRADE_SUSTAIN_MS = 15_000;

/**
 * Self-monitoring effects-quality tier switch, implementing spike 0-2's
 * "Switching criteria" verbatim:
 *
 * - rolling-median FPS < 45 for > 3 consecutive seconds -> drop one tier.
 * - rolling-median FPS >= 55 sustained for > 15s -> upgrade one tier.
 * - a manual `forceCpuBudgetExceeded()` downgrade path is exposed for a
 *   future CPU%-based signal (not available to a WebView-hosted page
 *   without a native IPC round trip); FPS is the only signal driving
 *   automatic switching today.
 *
 * A plain class (not a hook) so hysteresis logic is unit-testable with
 * synthetic `(fps, timestamp)` sequences, independent of real rAF timing -
 * see `TierController.test.ts`.
 */
export class TierController {
  private tier: EffectsTier;
  private belowSinceMs: number | null = null;
  private aboveSinceMs: number | null = null;

  constructor(initialTier: EffectsTier = "full") {
    this.tier = initialTier;
  }

  get currentTier(): EffectsTier {
    return this.tier;
  }

  /**
   * Feed one fresh rolling-median FPS sample (recommended cadence: ~1/s).
   * Returns the (possibly just-changed) current tier.
   */
  recordSample(rollingMedianFps: number, nowMs: number): EffectsTier {
    if (rollingMedianFps < DOWNGRADE_FPS_THRESHOLD) {
      this.aboveSinceMs = null;
      if (this.belowSinceMs === null) this.belowSinceMs = nowMs;
      if (this.tier !== "minimal" && nowMs - this.belowSinceMs >= DOWNGRADE_SUSTAIN_MS) {
        this.tier = nextLowerTier(this.tier);
        this.belowSinceMs = null;
      }
      return this.tier;
    }

    this.belowSinceMs = null;
    if (rollingMedianFps >= UPGRADE_FPS_THRESHOLD) {
      if (this.aboveSinceMs === null) this.aboveSinceMs = nowMs;
      if (this.tier !== "full" && nowMs - this.aboveSinceMs >= UPGRADE_SUSTAIN_MS) {
        this.tier = nextHigherTier(this.tier);
        this.aboveSinceMs = null;
      }
    } else {
      // Between the two thresholds: neither streak progresses (hysteresis band).
      this.aboveSinceMs = null;
    }
    return this.tier;
  }

  /** Immediate downgrade, bypassing the sustain window (e.g. a future CPU%-budget signal). */
  forceCpuBudgetExceeded(): EffectsTier {
    this.belowSinceMs = null;
    this.aboveSinceMs = null;
    if (this.tier !== "minimal") this.tier = nextLowerTier(this.tier);
    return this.tier;
  }

  /** Pins the tier directly (e.g. `prefers-reduced-motion` forcing "minimal"), clearing streaks. */
  setTier(tier: EffectsTier): void {
    this.tier = tier;
    this.belowSinceMs = null;
    this.aboveSinceMs = null;
  }
}
