import { createContext, useContext, useEffect, useRef } from "react";
import type { GlowOptions } from "./GlowRegistry";

export interface EffectsLayerApi {
  registerGlow: (getRect: () => DOMRect | null, options: GlowOptions) => string;
  unregisterGlow: (id: string) => void;
  updateGlow: (id: string, options: Partial<GlowOptions>) => void;
}

export const EffectsLayerContext = createContext<EffectsLayerApi | null>(null);

/**
 * `EffectsScene.syncGlowMeshes` reads every registered region's rect on
 * every animation frame, so whatever closure a region registers as its
 * `getRect` has to be cheap to call on every frame - it must never be the
 * raw `getBoundingClientRect()` call itself. `useGlowRegion` below measures
 * once on registration and caches the result; the registered `getRect`
 * closure only ever returns that cache.
 *
 * The cache is refreshed - i.e. `getBoundingClientRect()` is actually
 * called again - only in reaction to something that could plausibly have
 * moved or resized the element, never on a fixed per-frame schedule, so a
 * read is never forced mid-frame competing with the OGL draw call:
 *
 * - a `ResizeObserver` on the element itself, one per region - catches the
 *   element's own box changing size (content growth, font load, layout
 *   mode change).
 * - a single module-shared `MutationObserver` on `document.body` - catches
 *   what a `ResizeObserver` alone cannot: the element's own box staying the
 *   same size while it *moves*, because some other element (e.g. a sibling
 *   panel re-rendered by the once-a-second resource snapshot) grew or
 *   shrank above it.
 * - a single module-shared `window` `resize` listener.
 * - a single module-shared capture-phase `scroll` listener on `window` -
 *   scroll events don't bubble, but a capturing listener still observes
 *   scrolling on any nested scroll container, including the page itself.
 *
 * These are shared across every mounted region (not one MutationObserver /
 * listener pair per region) so the observers themselves never become a new
 * per-region, per-frame cost; only the `ResizeObserver` is genuinely
 * per-region, and it is disconnected on unregister.
 */
type LayoutChangeCallback = () => void;

let sharedMutationObserver: MutationObserver | null = null;
let sharedListenersAttached = false;
const layoutChangeSubscribers = new Set<LayoutChangeCallback>();

function notifyLayoutChangeSubscribers(): void {
  for (const callback of layoutChangeSubscribers) callback();
}

/** Subscribes to app-wide "layout may have changed" events, lazily attaching the shared listeners for the first subscriber and tearing them down once the last one leaves. */
function subscribeToLayoutChanges(callback: LayoutChangeCallback): () => void {
  layoutChangeSubscribers.add(callback);

  if (!sharedListenersAttached && typeof window !== "undefined") {
    sharedListenersAttached = true;
    window.addEventListener("resize", notifyLayoutChangeSubscribers);
    window.addEventListener("scroll", notifyLayoutChangeSubscribers, {
      capture: true,
      passive: true,
    });
    if (typeof MutationObserver !== "undefined" && document.body) {
      sharedMutationObserver = new MutationObserver(notifyLayoutChangeSubscribers);
      sharedMutationObserver.observe(document.body, {
        subtree: true,
        childList: true,
        attributes: true,
        characterData: true,
      });
    }
  }

  return () => {
    layoutChangeSubscribers.delete(callback);
    if (layoutChangeSubscribers.size === 0 && sharedListenersAttached) {
      sharedListenersAttached = false;
      window.removeEventListener("resize", notifyLayoutChangeSubscribers);
      window.removeEventListener("scroll", notifyLayoutChangeSubscribers, { capture: true });
      sharedMutationObserver?.disconnect();
      sharedMutationObserver = null;
    }
  };
}

/**
 * Declarative glow registration for a DOM element, per plan step 5
 * (components "register glow/bloom/particle regions... instead of each
 * component applying its own CSS `filter: blur()`"). Pass a ref to the
 * element that should glow; registration/cleanup and rect tracking (see
 * above) are handled here.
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

    const cache: { rect: DOMRect | null } = { rect: null };
    const measure = () => {
      cache.rect = elementRef.current?.getBoundingClientRect() ?? null;
    };
    measure();

    const id = api.registerGlow(() => cache.rect, { color, intensity });
    idRef.current = id;

    const element = elementRef.current;
    let resizeObserver: ResizeObserver | null = null;
    if (element && typeof ResizeObserver !== "undefined") {
      resizeObserver = new ResizeObserver(measure);
      resizeObserver.observe(element);
    }
    const unsubscribe = subscribeToLayoutChanges(measure);

    return () => {
      api.unregisterGlow(id);
      idRef.current = null;
      resizeObserver?.disconnect();
      unsubscribe();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [api, color]);

  useEffect(() => {
    if (!api || !idRef.current) return;
    api.updateGlow(idRef.current, { color, intensity });
  }, [api, color, intensity]);
}
