/**
 * GLSL sources for `EffectsScene`. The sigil/particle/bloom shaders are
 * copied (not imported) from `spikes/webview-render/src/components/
 * EffectsLayer.tsx`, which validated this downscale-blur-upscale bloom
 * pipeline against spike 0-2's thresholds - see
 * `temp/research/spike-0-2-results.md`. The glow-quad shaders are new, for
 * the `registerGlow` scene API (per-region glow instead of per-component
 * CSS `filter: blur()`).
 */

export const sigilVertex = /* glsl */ `
  attribute vec3 position;
  attribute vec3 normal;
  uniform mat4 modelViewMatrix;
  uniform mat4 projectionMatrix;
  uniform mat3 normalMatrix;
  varying vec3 vNormal;
  void main() {
    vNormal = normalize(normalMatrix * normal);
    gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0);
  }
`;

export const sigilFragment = /* glsl */ `
  precision highp float;
  uniform float uTime;
  varying vec3 vNormal;
  void main() {
    float fres = pow(1.0 - abs(vNormal.z), 2.0);
    vec3 col = mix(vec3(0.1, 0.55, 1.0), vec3(0.7, 0.3, 1.0), 0.5 + 0.5 * sin(uTime * 0.7));
    gl_FragColor = vec4(col * (0.4 + 1.6 * fres), 1.0);
  }
`;

export const particleVertex = /* glsl */ `
  attribute vec3 position;
  attribute float aSeed;
  uniform mat4 modelViewMatrix;
  uniform mat4 projectionMatrix;
  uniform float uTime;
  varying float vSeed;
  void main() {
    vSeed = aSeed;
    float angle = uTime * (0.15 + aSeed * 0.25) + aSeed * 6.2831;
    mat2 rot = mat2(cos(angle), -sin(angle), sin(angle), cos(angle));
    vec3 p = position;
    p.xz = rot * p.xz;
    p.y += sin(uTime * 0.6 + aSeed * 10.0) * 0.15;
    vec4 mvPosition = modelViewMatrix * vec4(p, 1.0);
    gl_PointSize = (2.0 + aSeed * 3.0) * (60.0 / -mvPosition.z);
    gl_Position = projectionMatrix * mvPosition;
  }
`;

export const particleFragment = /* glsl */ `
  precision highp float;
  varying float vSeed;
  void main() {
    vec2 uv = gl_PointCoord - 0.5;
    float d = length(uv);
    if (d > 0.5) discard;
    float a = smoothstep(0.5, 0.0, d);
    vec3 col = mix(vec3(0.4, 0.8, 1.0), vec3(0.8, 0.5, 1.0), vSeed);
    gl_FragColor = vec4(col * a, a);
  }
`;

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
