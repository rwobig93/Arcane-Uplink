import type { EffectsTier } from "./types";

const WEAK_RENDERER_PATTERN =
  /software|swiftshader|llvmpipe|microsoft basic render|basic render driver/i;

/**
 * Best-effort `UNMASKED_RENDERER_WEBGL` read via a throwaway canvas, per
 * spike 0-2's switching criteria ("detect integrated/software rendering via
 * `WEBGL_debug_renderer_info`'s `UNMASKED_RENDERER_WEBGL`"). Returns `null`
 * when the extension/context is unavailable (e.g. jsdom in unit tests) -
 * callers must treat that as "unknown", not "weak".
 */
export function getUnmaskedRenderer(): string | null {
  try {
    const canvas = document.createElement("canvas");
    const gl = (canvas.getContext("webgl2") ??
      canvas.getContext("webgl")) as WebGLRenderingContext | null;
    if (!gl) return null;
    const ext = gl.getExtension("WEBGL_debug_renderer_info");
    if (!ext) return null;
    const renderer = gl.getParameter(ext.UNMASKED_RENDERER_WEBGL);
    return typeof renderer === "string" ? renderer : null;
  } catch {
    return null;
  }
}

/**
 * Static starting tier by platform/GPU detection at launch, per spike 0-2:
 * default Full on Windows/WebView2, Reduced on WebKitGTK (until a real
 * `scripts/measure.sh` run confirms Full), Minimal for a known-weak
 * (software/integrated) renderer string regardless of platform.
 */
export function detectInitialTier(): EffectsTier {
  const renderer = getUnmaskedRenderer();
  if (renderer && WEAK_RENDERER_PATTERN.test(renderer)) return "minimal";

  const ua = typeof navigator === "undefined" ? "" : navigator.userAgent;
  if (ua.includes("Windows")) return "full";
  return "reduced";
}
