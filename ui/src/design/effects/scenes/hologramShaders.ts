/**
 * GLSL sources for `HologramScene`: a faint perspective grid floor with a
 * slow depth sweep, a full-screen scanline overlay with its own slower
 * sweep band, and a field of flickering glyph particles. All three read
 * `uPrimary`/`uSecondary`/`uSpeed` from the active theme's
 * `effects.palette`/`effects.speed` (`tokens/themes.ts`) - never hard-coded
 * colours or pace, so the scene follows whichever theme selects it.
 */

export const gridVertex = /* glsl */ `
  attribute vec3 position;
  attribute vec2 uv;
  uniform mat4 modelViewMatrix;
  uniform mat4 projectionMatrix;
  varying vec2 vUv;
  void main() {
    vUv = uv;
    gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0);
  }
`;

export const gridFragment = /* glsl */ `
  precision highp float;
  uniform float uTime;
  uniform float uSpeed;
  uniform vec3 uPrimary;
  uniform vec3 uSecondary;
  varying vec2 vUv;

  // Fixed-width grid lines (no derivatives - fwidth/OES_standard_derivatives
  // isn't guaranteed on WebGL1, and this host also targets WebGL2 fallback).
  float gridLine(vec2 uv, float cells, float width) {
    vec2 cell = fract(uv * cells);
    vec2 edge = min(smoothstep(0.0, width, cell), smoothstep(1.0, 1.0 - width, cell));
    return 1.0 - min(edge.x, edge.y);
  }

  void main() {
    float fade = smoothstep(1.0, 0.1, vUv.y);
    float grid = gridLine(vUv, 20.0, 0.035) * fade;

    float sweepPos = fract(uTime * uSpeed * 0.15);
    float sweep = smoothstep(0.06, 0.0, abs(vUv.y - sweepPos)) * fade;

    vec3 col = mix(uPrimary, uSecondary, vUv.y);
    float alpha = clamp(grid * 0.35 + sweep * 0.9, 0.0, 1.0);
    gl_FragColor = vec4(col * alpha, alpha);
  }
`;

/** Screen-space full-window quad (NDC positions, camera-independent - matches `shaders.ts`'s glow quads). */
export const scanlineVertex = /* glsl */ `
  attribute vec2 position;
  attribute vec2 uv;
  varying vec2 vUv;
  void main() {
    vUv = uv;
    gl_Position = vec4(position, 0.0, 1.0);
  }
`;

export const scanlineFragment = /* glsl */ `
  precision highp float;
  uniform float uTime;
  uniform float uSpeed;
  uniform vec3 uPrimary;
  varying vec2 vUv;
  void main() {
    float lines = sin(vUv.y * 240.0) * 0.5 + 0.5;
    float bandAlpha = smoothstep(0.85, 1.0, lines) * 0.07;

    float sweepPos = fract(uTime * uSpeed * 0.08);
    float sweep = smoothstep(0.03, 0.0, abs(vUv.y - sweepPos)) * 0.22;

    float alpha = bandAlpha + sweep;
    gl_FragColor = vec4(uPrimary * alpha, alpha);
  }
`;

export const glyphVertex = /* glsl */ `
  attribute vec3 position;
  attribute float aSeed;
  uniform mat4 modelViewMatrix;
  uniform mat4 projectionMatrix;
  uniform float uTime;
  uniform float uSpeed;
  varying float vSeed;
  varying float vFlicker;
  void main() {
    vSeed = aSeed;
    float t = uTime * uSpeed;
    vFlicker = step(0.5, fract(sin(aSeed * 43758.5453 + floor(t * 3.0 + aSeed * 10.0)) * 10000.0));
    vec3 p = position;
    p.y += sin(t * 0.5 + aSeed * 12.0) * 0.08;
    vec4 mvPosition = modelViewMatrix * vec4(p, 1.0);
    gl_PointSize = (2.0 + aSeed * 2.5) * (60.0 / -mvPosition.z);
    gl_Position = projectionMatrix * mvPosition;
  }
`;

export const glyphFragment = /* glsl */ `
  precision highp float;
  uniform vec3 uPrimary;
  uniform vec3 uSecondary;
  varying float vSeed;
  varying float vFlicker;
  void main() {
    vec2 uv = gl_PointCoord - 0.5;
    float d = length(uv);
    if (d > 0.5) discard;
    float a = smoothstep(0.5, 0.0, d) * mix(0.15, 1.0, vFlicker);
    vec3 col = mix(uPrimary, uSecondary, vSeed);
    gl_FragColor = vec4(col * a, a);
  }
`;
