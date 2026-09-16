import { createContext, useContext, useEffect, useRef } from "react";
import type { GlowOptions } from "./GlowRegistry";

export interface EffectsLayerApi {
  registerGlow: (getRect: () => DOMRect | null, options: GlowOptions) => string;
  unregisterGlow: (id: string) => void;
  updateGlow: (id: string, options: Partial<GlowOptions>) => void;
}

export const EffectsLayerContext = createContext<EffectsLayerApi | null>(null);

/**
 * Declarative glow registration for a DOM element, per plan step 5
 * (components "register glow/bloom/particle regions... instead of each
 * component applying its own CSS `filter: blur()`"). Pass a ref to the
 * element that should glow; registration/cleanup and per-frame rect
 * tracking are handled here.
 *
 * Safe to call when no `<EffectsLayer>` is mounted (e.g. an isolated
 * catalogue story) - becomes a no-op.
 */
export function useGlowRegion(
  elementRef: React.RefObject<HTMLElement | null>,
  options: GlowOptions | null,
): void {
  const api = useContext(EffectsLayerContext);
  const idRef = useRef<string | null>(null);
  const color = options?.color;
  const intensity = options?.intensity ?? 1;

  useEffect(() => {
    if (!api || !color) return;
    const id = api.registerGlow(() => elementRef.current?.getBoundingClientRect() ?? null, {
      color,
      intensity,
    });
    idRef.current = id;
    return () => {
      api.unregisterGlow(id);
      idRef.current = null;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [api, color]);

  useEffect(() => {
    if (!api || !idRef.current) return;
    api.updateGlow(idRef.current, { color, intensity });
  }, [api, color, intensity]);
}
