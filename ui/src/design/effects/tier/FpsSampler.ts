/**
 * Rolling ~1s moving-average FPS, sampled from real frame timestamps - same
 * technique as the spike's `lib/measurement.ts` `fpsAvg1s`. Feeds
 * `TierController.recordSample` once per second.
 */
export class FpsSampler {
  private frameTimes: number[] = [];

  /** Record one frame timestamp (ms, e.g. from `requestAnimationFrame`). */
  recordFrame(nowMs: number): void {
    this.frameTimes.push(nowMs);
    const cutoff = nowMs - 1000;
    while (this.frameTimes.length > 1 && this.frameTimes[0] < cutoff) {
      this.frameTimes.shift();
    }
  }

  /** Frames recorded within the trailing ~1s window, i.e. the current FPS estimate. */
  get rollingFps(): number {
    return this.frameTimes.length > 1 ? this.frameTimes.length : 0;
  }

  reset(): void {
    this.frameTimes = [];
  }
}
