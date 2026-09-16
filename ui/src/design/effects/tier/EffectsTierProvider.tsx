import { useEffect, useMemo, useState, type ReactNode } from "react";

import { usePrefersReducedMotion } from "../../hooks/usePrefersReducedMotion";
import { useIsDocumentVisible } from "../../hooks/useIsDocumentVisible";
import { EffectsTierContext } from "./EffectsTierContext";
import { FpsSampler } from "./FpsSampler";
import { TierController } from "./TierController";
import { TIER_CONFIGS, type EffectsTier } from "./types";
import { detectInitialTier } from "./gpuDetection";

export interface EffectsTierProviderProps {
  children: ReactNode;
  /** Overrides platform/GPU auto-detection - primarily for stories/tests. */
  initialTier?: EffectsTier;
}

/**
 * Owns the FPS-hysteresis tier state machine described in
 * `temp/research/spike-0-2-results.md` and exposes it via
 * `useEffectsTier()`. Responsibilities:
 *
 * - Picks a starting tier from platform/GPU detection (`detectInitialTier`).
 * - Samples a rolling ~1s FPS average once per second and feeds it to a
 *   `TierController`, updating React state on tier changes (hysteresis
 *   logic lives in `TierController`, unit-tested independently).
 * - Stops the FPS-sampling loop entirely - not just visually - while
 *   `prefers-reduced-motion` is set (plan step 7) or the document is
 *   hidden (plan step 8); the *exposed* tier is separately forced to
 *   "minimal" during reduced motion (computed at read time, not written
 *   back into the controller, so its hysteresis state is preserved and
 *   resumed exactly where it left off once reduced motion is lifted).
 */
export function EffectsTierProvider({ children, initialTier }: EffectsTierProviderProps) {
  const prefersReducedMotion = usePrefersReducedMotion();
  const isVisible = useIsDocumentVisible();

  // `useState`'s lazy initializer (not a ref) is the correct "create once"
  // idiom here: it also lets `tier`'s initial value read the controller
  // safely, since both are evaluated in the same first-render pass.
  const [controller] = useState<TierController>(
    () => new TierController(initialTier ?? detectInitialTier()),
  );
  const [sampler] = useState(() => new FpsSampler());
  const [tier, setTier] = useState<EffectsTier>(() => controller.currentTier);

  useEffect(() => {
    if (prefersReducedMotion || !isVisible) return;

    let rafId = 0;
    let lastSampleSecond = -1;

    const tick = (now: number) => {
      sampler.recordFrame(now);
      const second = Math.floor(now / 1000);
      if (second !== lastSampleSecond) {
        lastSampleSecond = second;
        const next = controller.recordSample(sampler.rollingFps, now);
        setTier((prev) => (prev === next ? prev : next));
      }
      rafId = requestAnimationFrame(tick);
    };
    rafId = requestAnimationFrame(tick);

    return () => {
      cancelAnimationFrame(rafId);
      sampler.reset();
    };
  }, [prefersReducedMotion, isVisible, controller, sampler]);

  const effectiveTier: EffectsTier = prefersReducedMotion ? "minimal" : tier;

  const value = useMemo(
    () => ({
      tier: effectiveTier,
      config: TIER_CONFIGS[effectiveTier],
      prefersReducedMotion,
      isVisible,
    }),
    [effectiveTier, prefersReducedMotion, isVisible],
  );

  return <EffectsTierContext.Provider value={value}>{children}</EffectsTierContext.Provider>;
}
