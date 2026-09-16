import { createContext, useContext } from "react";
import { TIER_CONFIGS, type EffectsTier, type TierConfig } from "./types";

export interface EffectsTierContextValue {
  tier: EffectsTier;
  config: TierConfig;
  prefersReducedMotion: boolean;
  isVisible: boolean;
}

export const EffectsTierContext = createContext<EffectsTierContextValue>({
  tier: "full",
  config: TIER_CONFIGS.full,
  prefersReducedMotion: false,
  isVisible: true,
});

/**
 * Current effects-quality tier (+ its config, reduced-motion and visibility
 * state). `EffectsLayer` and any other continuous-animation consumer
 * (charts, map overlays, flow-graph edges) should read this instead of
 * deciding effect intensity on their own.
 */
export function useEffectsTier(): EffectsTierContextValue {
  return useContext(EffectsTierContext);
}
