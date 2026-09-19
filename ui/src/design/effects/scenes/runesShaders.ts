/**
 * GLSL sources for `RunesScene`: a full-screen procedural rock background
 * (value-noise stone texture with hairline cracks) overlaid with a sparse
 * grid of SDF-stroke rune glyphs, each fading its glow in and out on its
 * own staggered per-cell timer with an occasional light pulse travelling
 * along its strokes, plus a field of drifting ember point-particles. Every
 * glyph/ember colour reads `uPrimary`/`uSecondary` from the active theme's
 * `effects.palette` and paces itself from `uSpeed` (`effects.speed`,
 * `tokens/themes.ts`) - nothing here is a bundled image or SVG asset, it is
 * all authored directly in these two shaders per the 6-7 plan's "no image
 * assets" decision.
 */

/** Screen-space full-window quad (NDC positions, camera-independent - matches `hologramShaders.ts`'s scanline quad). */
export const rockVertex = /* glsl */ `
  attribute vec2 position;
  attribute vec2 uv;
  varying vec2 vUv;
  void main() {
    vUv = uv;
    gl_Position = vec4(position, 0.0, 1.0);
  }
`;

export const rockFragment = /* glsl */ `
  precision highp float;
  uniform float uTime;
  uniform float uSpeed;
  uniform float uActive;
  uniform float uFadeRate;
  uniform vec2 uResolution;
  uniform vec3 uPrimary;
  uniform vec3 uSecondary;
  varying vec2 vUv;

  float hash21(vec2 p) {
    p = fract(p * vec2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return fract(p.x * p.y);
  }

  float valueNoise(vec2 p) {
    vec2 i = floor(p);
    vec2 f = fract(p);
    float a = hash21(i);
    float b = hash21(i + vec2(1.0, 0.0));
    float c = hash21(i + vec2(0.0, 1.0));
    float d = hash21(i + vec2(1.0, 1.0));
    vec2 u = f * f * (3.0 - 2.0 * f);
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
  }

  // 4-octave fractal value noise - the rock's mottled stone base.
  float fbm(vec2 p) {
    float sum = 0.0;
    float amp = 0.5;
    for (int i = 0; i < 4; i++) {
      sum += amp * valueNoise(p);
      p *= 2.02;
      amp *= 0.5;
    }
    return sum;
  }

  // Distance + normalised arc-length progress (0..1) along a line segment.
  vec2 segmentField(vec2 p, vec2 a, vec2 b, float sOffset, float sScale) {
    vec2 pa = p - a;
    vec2 ba = b - a;
    float h = clamp(dot(pa, ba) / dot(ba, ba), 0.0, 1.0);
    float d = length(pa - ba * h);
    return vec2(d, sOffset + h * sScale);
  }

  // One of 4 hand-authored 3-stroke rune glyphs in [-0.5, 0.5] local cell
  // space, picked per-cell below - a small bundled "glyph atlas" expressed
  // as SDF strokes instead of image/SVG data.
  vec2 glyphField(vec2 p, int pattern) {
    vec2 a0, b0, a1, b1, a2, b2;
    if (pattern == 0) {
      a0 = vec2(0.0, -0.4); b0 = vec2(0.0, 0.4);
      a1 = vec2(0.0, 0.1); b1 = vec2(0.28, 0.4);
      a2 = vec2(0.0, -0.1); b2 = vec2(-0.28, -0.4);
    } else if (pattern == 1) {
      a0 = vec2(-0.3, -0.35); b0 = vec2(0.3, 0.35);
      a1 = vec2(-0.3, 0.35); b1 = vec2(0.3, -0.35);
      a2 = vec2(-0.3, 0.0); b2 = vec2(0.3, 0.0);
    } else if (pattern == 2) {
      a0 = vec2(-0.25, -0.4); b0 = vec2(-0.25, 0.4);
      a1 = vec2(-0.25, 0.4); b1 = vec2(0.28, 0.15);
      a2 = vec2(-0.25, 0.05); b2 = vec2(0.2, -0.4);
    } else {
      a0 = vec2(0.0, -0.4); b0 = vec2(0.0, 0.0);
      a1 = vec2(0.0, 0.0); b1 = vec2(0.3, 0.25);
      a2 = vec2(0.0, 0.0); b2 = vec2(-0.3, 0.25);
    }
    vec2 r0 = segmentField(p, a0, b0, 0.0, 1.0 / 3.0);
    vec2 r1 = segmentField(p, a1, b1, 1.0 / 3.0, 1.0 / 3.0);
    vec2 r2 = segmentField(p, a2, b2, 2.0 / 3.0, 1.0 / 3.0);
    vec2 best = r0;
    if (r1.x < best.x) best = r1;
    if (r2.x < best.x) best = r2;
    return best;
  }

  void main() {
    vec2 aspectUv = vUv * vec2(uResolution.x / max(uResolution.y, 1.0), 1.0);

    float rock = fbm(aspectUv * 3.0);
    float cracks = smoothstep(0.02, 0.0, abs(fbm(aspectUv * 6.0 + 100.0) - 0.5) - 0.46);
    vec3 stoneDark = vec3(0.05, 0.045, 0.04);
    vec3 stoneLight = vec3(0.16, 0.145, 0.12);
    vec3 rockColor = mix(stoneDark, stoneLight, rock) - cracks * 0.05;

    // Sparse rune grid: ~1 in 3 cells carries a glyph.
    float density = 5.0;
    vec2 gridUv = aspectUv * density;
    vec2 cellId = floor(gridUv);
    vec2 cellUv = fract(gridUv) - 0.5;

    float occupied = step(hash21(cellId), 0.32);
    int pattern = int(floor(hash21(cellId + 7.7) * 4.0));
    vec2 field = glyphField(cellUv, pattern);
    float glyphMask = 1.0 - smoothstep(0.03, 0.06, field.x);

    // Each rune's glow fades in/out on its own staggered timer; uFadeRate
    // slows this at low tiers (no particle budget) per the plan's "low tier
    // renders a static rock texture with slow fades" step. uActive (0
    // while reduced-motion/hidden) freezes the animated envelope down to a
    // single dim, unmoving value instead of hiding the glyph outright, so
    // reduced motion still shows "static rock with the runes dimly lit".
    float phase = hash21(cellId + 3.3) * 6.2831;
    float animatedEnvelope =
      0.25 + 0.75 * (0.5 + 0.5 * sin(uTime * uSpeed * 0.35 * uFadeRate + phase));
    float envelope = mix(0.22, animatedEnvelope, uActive);

    // An occasional light pulse travels along the glyph's strokes - a short
    // bright band sweeping through field.y (0..1 arc-length progress),
    // replayed on a staggered per-cell period.
    float pulsePeriod = 4.0 + hash21(cellId + 9.1) * 3.0;
    float pulseTime = mod(uTime * uSpeed + hash21(cellId + 5.5) * pulsePeriod * 10.0, pulsePeriod);
    float pulseActive = step(pulseTime, 1.2);
    float travel = clamp(pulseTime / 1.2, 0.0, 1.0);
    float pulseBand = smoothstep(0.18, 0.0, abs(field.y - travel)) * pulseActive * uActive;

    float glow = (envelope * 0.6 + pulseBand * 0.9) * glyphMask * occupied;
    vec3 glyphColor = mix(uPrimary, uSecondary, clamp(field.y + pulseBand, 0.0, 1.0));

    gl_FragColor = vec4(rockColor + glyphColor * glow, 1.0);
  }
`;

export const emberVertex = /* glsl */ `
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
    vFlicker = 0.4 + 0.6 * (0.5 + 0.5 * sin(t * (0.6 + aSeed * 1.4) + aSeed * 20.0));
    vec3 p = position;
    // Slow upward drift that wraps around instead of ever leaving the field.
    p.y += fract(t * (0.05 + aSeed * 0.04) + aSeed) * 3.0 - 1.5;
    p.x += sin(t * 0.3 + aSeed * 8.0) * 0.15;
    vec4 mvPosition = modelViewMatrix * vec4(p, 1.0);
    gl_PointSize = (1.5 + aSeed * 2.0) * (50.0 / -mvPosition.z);
    gl_Position = projectionMatrix * mvPosition;
  }
`;

export const emberFragment = /* glsl */ `
  precision highp float;
  uniform vec3 uPrimary;
  uniform vec3 uSecondary;
  varying float vSeed;
  varying float vFlicker;
  void main() {
    vec2 uv = gl_PointCoord - 0.5;
    float d = length(uv);
    if (d > 0.5) discard;
    float a = smoothstep(0.5, 0.0, d) * vFlicker;
    vec3 col = mix(uSecondary, uPrimary, vSeed);
    gl_FragColor = vec4(col * a, a);
  }
`;
