export { EffectsTierProvider } from "./EffectsTierProvider";
export { useEffectsTier } from "./EffectsTierContext";
export {
  TierController,
  DOWNGRADE_FPS_THRESHOLD,
  DOWNGRADE_SUSTAIN_MS,
  UPGRADE_FPS_THRESHOLD,
  UPGRADE_SUSTAIN_MS,
} from "./TierController";
export { FpsSampler } from "./FpsSampler";
export { detectInitialTier, getUnmaskedRenderer } from "./gpuDetection";
export { TIER_CONFIGS, TIER_ORDER, nextLowerTier, nextHigherTier } from "./types";
export type {
  EffectsTier,
  TierConfig,
  BloomConfig,
  MapOverlayMode,
  ChartAnimationMode,
} from "./types";
