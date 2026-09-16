/**
 * Shared rAF-throttle utility (spike 0-2 mitigation #1: "cap all
 * continuously-animating effects to a fixed max frame rate ... do not rely
 * on vsync alone"). Wraps `requestAnimationFrame` so `callback` only runs
 * when at least `1000 / maxFps` ms have elapsed since the previous call,
 * instead of every vsync tick (which the spike measured running at
 * 150-180fps with zero visual benefit on a non-vsync-throttled host).
 */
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
    if (now - this.lastRunMs >= minFrameMs) {
      this.lastRunMs = now;
      this.callback(now);
    }
    this.rafId = requestAnimationFrame(this.tick);
  };
}
