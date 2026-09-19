import { useEffect, useRef, type ReactNode } from "react";

import { useTheme } from "../theme/ThemeContext";
import { RafThrottle } from "./rafThrottle";
import { EffectsScene } from "./EffectsScene";
import { GlowRegistry, type GlowOptions } from "./GlowRegistry";
import { EffectsLayerContext, type EffectsLayerApi } from "./EffectsLayerContext";
import type { ThemeEffectsConfig } from "./scenes";
import { useEffectsTier } from "./tier/EffectsTierContext";
import "./effectsLayer.css";

export interface EffectsLayerProps {
  children?: ReactNode;
}

/** Falls back to a decoration-free "none" scene if a theme doesn't (yet) declare an `effects` descriptor. */
const DEFAULT_THEME_EFFECTS: ThemeEffectsConfig = {
  scene: "none",
  palette: { primary: "#ffffff", secondary: "#ffffff" },
  speed: 1,
};

/**
 * The single shared full-window WebGL effects canvas (plan step 5 - "Keep
 * `EffectsLayer` a single shared canvas instance, not one per component").
 * Renders the ambient sigil/particles + every registered glow region
 * through one bloom pipeline, throttled to the active tier's frame-rate
 * cap (spike mitigation #1) and paused entirely - no rAF scheduled at all -
 * while the document is hidden (mitigation #5) or reduced motion disables
 * ambient animation (plan step 7; glow regions still render, see
 * `EffectsScene.render`'s `active` flag).
 *
 * Wrap the app (or a route) in `<EffectsLayer>`; descendants call
 * `useGlowRegion(ref, { color })` to opt into a glow instead of applying
 * their own CSS blur.
 */
export function EffectsLayer({ children }: EffectsLayerProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const sceneRef = useRef<EffectsScene | null>(null);
  const throttleRef = useRef<RafThrottle | null>(null);
  const registryRef = useRef(new GlowRegistry());
  const { config, prefersReducedMotion, isVisible } = useEffectsTier();
  const { theme } = useTheme();

  // Refs mirroring the latest tier/theme state for the rAF loop created
  // once below to read via closure, without needing to recreate the WebGL
  // context on every change. Synced in effects (not during render) per
  // the rules-of-hooks "no ref writes during render" rule.
  const configRef = useRef(config);
  const glowIntensityRef = useRef(theme.glowIntensity);
  const activeRef = useRef(!prefersReducedMotion);
  const effectsConfigRef = useRef(theme.effects ?? DEFAULT_THEME_EFFECTS);

  useEffect(() => {
    configRef.current = config;
  }, [config]);
  useEffect(() => {
    glowIntensityRef.current = theme.glowIntensity;
  }, [theme.glowIntensity]);
  useEffect(() => {
    activeRef.current = !prefersReducedMotion;
  }, [prefersReducedMotion]);
  useEffect(() => {
    effectsConfigRef.current = theme.effects ?? DEFAULT_THEME_EFFECTS;
  }, [theme.effects]);

  // Mount once: WebGL context creation is comparatively expensive, so the
  // scene/canvas lifecycle is independent of tier/theme/visibility changes,
  // which are instead pushed into the running scene via refs and the
  // effects below.
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const scene = new EffectsScene(canvas, configRef.current, effectsConfigRef.current);
    sceneRef.current = scene;

    // Single resize path, used both for the initial size (the canvas's own
    // `clientWidth`/`clientHeight` are never a safe source - see
    // `EffectsScene`'s constructor comment) and every subsequent window
    // resize. The canvas is a `position: fixed; inset: 0` full-window
    // layer (`effectsLayer.css`), so the viewport's own size is exactly
    // what it should render at.
    const resize = () => scene.resize(window.innerWidth, window.innerHeight);
    resize();
    window.addEventListener("resize", resize);

    const start = performance.now();
    const throttle = new RafThrottle(
      (now) => {
        scene.render(
          (now - start) / 1000,
          registryRef.current,
          glowIntensityRef.current,
          activeRef.current,
        );
      },
      () => configRef.current.frameRateCap,
    );
    throttleRef.current = throttle;

    return () => {
      throttle.stop();
      throttleRef.current = null;
      window.removeEventListener("resize", resize);
      scene.dispose();
      sceneRef.current = null;
    };
  }, []);

  // Visibility-based pausing (plan step 8): stop scheduling rAF work at all
  // while the document/tab is hidden, rather than just rendering an
  // unseen frame.
  useEffect(() => {
    if (isVisible) throttleRef.current?.start();
    else throttleRef.current?.stop();
  }, [isVisible]);

  useEffect(() => {
    sceneRef.current?.setConfig(config);
  }, [config]);

  // Swaps the ambient scene (sigil/hologram/none/...) when the theme
  // changes, without recreating the WebGL context - see
  // `EffectsScene.setTheme`.
  useEffect(() => {
    sceneRef.current?.setTheme(theme.effects ?? DEFAULT_THEME_EFFECTS);
  }, [theme.effects]);

  const api: EffectsLayerApi = {
    registerGlow: (getRect: () => DOMRect | null, options: GlowOptions) =>
      registryRef.current.register(getRect, options),
    unregisterGlow: (id: string) => registryRef.current.unregister(id),
    updateGlow: (id: string, options: Partial<GlowOptions>) =>
      registryRef.current.update(id, options),
  };

  return (
    <EffectsLayerContext.Provider value={api}>
      <canvas ref={canvasRef} className="au-effects-canvas" aria-hidden="true" />
      {children}
    </EffectsLayerContext.Provider>
  );
}
