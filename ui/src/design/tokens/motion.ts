/**
 * Motion durations/easings. All component transitions read these tokens
 * (never hardcode a duration) so `prefers-reduced-motion` can zero them out
 * in one place - see `resolveMotionDuration` and
 * `../effects/tier/usePrefersReducedMotion.ts`.
 */
export const duration = {
  instant: "0ms",
  fast: "120ms",
  base: "200ms",
  slow: "400ms",
  ambient: "2000ms",
} as const;

export const easing = {
  standard: "cubic-bezier(0.2, 0, 0, 1)",
  decelerate: "cubic-bezier(0, 0, 0, 1)",
  accelerate: "cubic-bezier(0.3, 0, 1, 1)",
  linear: "linear",
} as const;

export type DurationToken = keyof typeof duration;

/**
 * Resolves a duration token to an actual CSS duration string, collapsing to
 * `0ms` when reduced motion is requested. Components should call this
 * instead of reading `duration` directly so the reduced-motion rule lives
 * in exactly one place.
 */
export function resolveMotionDuration(token: DurationToken, prefersReducedMotion: boolean): string {
  return prefersReducedMotion ? "0ms" : duration[token];
}
