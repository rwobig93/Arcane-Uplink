/**
 * Shared rAF-throttle utility (spike 0-2 mitigation #1: "cap all
 * continuously-animating effects to a fixed max frame rate ... do not rely
 * on vsync alone"). Wraps `requestAnimationFrame` so `callback` only runs
 * when at least `1000 / maxFps` ms have elapsed since the previous call,
 * instead of every vsync tick (which the spike measured running at
 * 150-180fps with zero visual benefit on a non-vsync-throttled host).
 */
/**
 * Slack allowed on the frame-budget comparison in `tick`. A display whose
 * refresh period divides the cap's period exactly - 240 Hz against a 60 fps
 * cap is 4 x 4.1667 ms, i.e. bit-for-bit `1000 / 60` - puts that comparison
 * on a knife edge that real (jittery) rAF timestamps land either side of, so
 * the loop alternates between 4- and 5-vsync frames and averages ~53 fps
 * instead of holding the 60 it asked for. That alternation is visible as a
 * constant stutter in a continuously-moving scene, and it makes the loop
 * maximally sensitive to any other main-thread work (a 1 Hz React commit is
 * enough to push a frame into the slow bucket). 1 ms is under a quarter of a
 * vsync at 240 Hz, so it only absorbs that jitter - it can never admit a
 * whole extra frame at 60/120/144/165 Hz.
 */
export const SCHEDULING_TOLERANCE_MS = 1;

export class RafThrottle {
  private rafId = 0;
  private lastRunMs = 0;
  private running = false;

  constructor(
    private callback: (timestampMs: number) => void,
    private getMaxFps: () => number,
  ) {}

  start(): void {
    if (this.running) return;
    this.running = true;
    this.rafId = requestAnimationFrame(this.tick);
  }

  stop(): void {
    this.running = false;
    if (this.rafId) cancelAnimationFrame(this.rafId);
    this.rafId = 0;
  }

  get isRunning(): boolean {
    return this.running;
  }

  private tick = (now: number): void => {
    if (!this.running) return;
    const minFrameMs = 1000 / Math.max(1, this.getMaxFps());
    if (now - this.lastRunMs >= minFrameMs - SCHEDULING_TOLERANCE_MS) {
      this.lastRunMs = now;
      this.callback(now);
    }
    this.rafId = requestAnimationFrame(this.tick);
  };
}
