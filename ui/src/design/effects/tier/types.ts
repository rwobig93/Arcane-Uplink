/**
 * Effects-quality tier model, per `temp/research/spike-0-2-results.md`
 * "Proposed effects-quality tier model" table. Every continuously-animating
 * consumer (EffectsLayer's bloom/particles, deck.gl-style map overlays,
 * chart/graph animated edges) reads its config from `TIER_CONFIGS[tier]`
 * instead of hardcoding effect intensity.
 */
export type EffectsTier = "full" | "reduced" | "minimal";

export interface BloomConfig {
  /** Bloom pass entirely skipped at "minimal" - never falls back to CSS `filter: blur()`. */
  enabled: boolean;
  /** Downscale factor for the bloom render target (e.g. 4 = 1/4 resolution). */
  downsample: number;
}

export type MapOverlayMode = "full" | "reduced" | "hidden";
export type ChartAnimationMode = "all" | "reduced" | "static";

export interface TierConfig {
  tier: EffectsTier;
  bloom: BloomConfig;
  particleCount: number;
  /** devicePixelRatio cap for WebGL/canvas layers (spike mitigation #4). */
  dprCap: number;
  /** Hard cap on the ambient rAF loop's frame rate (spike mitigation #1). */
  frameRateCap: number;
  mapOverlay: MapOverlayMode;
  chartAnimation: ChartAnimationMode;
}

export const TIER_CONFIGS: Record<EffectsTier, TierConfig> = {
  full: {
    tier: "full",
    bloom: { enabled: true, downsample: 4 },
    particleCount: 500,
    dprCap: 1.5,
    frameRateCap: 60,
    mapOverlay: "full",
    chartAnimation: "all",
  },
  reduced: {
    tier: "reduced",
    bloom: { enabled: true, downsample: 7 },
    particleCount: 150,
    dprCap: 1,
    frameRateCap: 30,
    mapOverlay: "reduced",
    chartAnimation: "reduced",
  },
  minimal: {
    tier: "minimal",
    bloom: { enabled: false, downsample: 8 },
    particleCount: 0,
    dprCap: 1,
    frameRateCap: 30,
    mapOverlay: "hidden",
    chartAnimation: "static",
  },
};

export const TIER_ORDER: EffectsTier[] = ["minimal", "reduced", "full"];

export function nextLowerTier(tier: EffectsTier): EffectsTier {
  const i = TIER_ORDER.indexOf(tier);
  return TIER_ORDER[Math.max(0, i - 1)];
}

export function nextHigherTier(tier: EffectsTier): EffectsTier {
  const i = TIER_ORDER.indexOf(tier);
  return TIER_ORDER[Math.min(TIER_ORDER.length - 1, i + 1)];
}
