/**
 * GLSL sources for `EffectsScene`'s own pipeline - the bloom passes and the
 * glow-quad shaders for the `registerGlow` scene API (per-region glow
 * instead of per-component CSS `filter: blur()`), shared by every ambient
 * scene kind. The bloom shaders are copied (not imported) from
 * `spikes/webview-render/src/components/EffectsLayer.tsx`, which validated
 * this downscale-blur-upscale bloom pipeline against spike 0-2's
 * thresholds - see `temp/research/spike-0-2-results.md`. Scene-specific
 * shaders (sigil, hologram, ...) live under `scenes/`.
 */

export const brightPassFragment = /* glsl */ `
  precision highp float;
  uniform sampler2D tMap;
  varying vec2 vUv;
  void main() {
    vec4 c = texture2D(tMap, vUv);
    float b = max(max(c.r, c.g), c.b);
    gl_FragColor = c * smoothstep(0.2, 0.6, b);
  }
`;

export const blurFragment = /* glsl */ `
  precision highp float;
  uniform sampler2D tMap;
  uniform vec2 uDirection;
  varying vec2 vUv;
  void main() {
    vec4 sum = vec4(0.0);
    sum += texture2D(tMap, vUv - 4.0 * uDirection) * 0.0162162162;
    sum += texture2D(tMap, vUv - 3.0 * uDirection) * 0.0540540541;
    sum += texture2D(tMap, vUv - 2.0 * uDirection) * 0.1216216216;
    sum += texture2D(tMap, vUv - 1.0 * uDirection) * 0.1945945946;
    sum += texture2D(tMap, vUv) * 0.2270270270;
    sum += texture2D(tMap, vUv + 1.0 * uDirection) * 0.1945945946;
    sum += texture2D(tMap, vUv + 2.0 * uDirection) * 0.1216216216;
    sum += texture2D(tMap, vUv + 3.0 * uDirection) * 0.0540540541;
    sum += texture2D(tMap, vUv + 4.0 * uDirection) * 0.0162162162;
    gl_FragColor = sum;
  }
`;

export const compositeFragment = /* glsl */ `
  precision highp float;
  uniform sampler2D tMap;
  uniform sampler2D tBloom;
  varying vec2 vUv;
  void main() {
    vec4 scene = texture2D(tMap, vUv);
    vec4 bloom = texture2D(tBloom, vUv);
    gl_FragColor = vec4(scene.rgb + bloom.rgb * 1.4, max(scene.a, bloom.a));
  }
`;

/** Screen-space quad (NDC positions supplied per-instance by `GlowRegion`) for `registerGlow` regions. */
export const glowQuadVertex = /* glsl */ `
  attribute vec2 position;
  attribute vec2 uv;
  varying vec2 vUv;
  void main() {
    vUv = uv;
    gl_Position = vec4(position, 0.0, 1.0);
  }
`;

/** Soft rounded-rect falloff, colour/intensity supplied per registered glow region. */
export const glowQuadFragment = /* glsl */ `
  precision highp float;
  uniform vec3 uColor;
  uniform float uIntensity;
  varying vec2 vUv;
  void main() {
    vec2 c = vUv * 2.0 - 1.0;
    float d = 1.0 - smoothstep(0.4, 1.0, length(c));
    gl_FragColor = vec4(uColor * d * uIntensity, d * uIntensity);
  }
`;
