import { afterEach, describe, expect, it, vi } from "vitest";

import { RafThrottle, SCHEDULING_TOLERANCE_MS } from "./rafThrottle";

/**
 * Drives `requestAnimationFrame` at a fixed, deliberately jittery vsync cadence so a throttle's
 * run pattern is a pure function of the display's refresh rate - the real-world variable behind
 * item 9-16 (a 60 fps cap on a 240 Hz panel sits exactly on a vsync multiple).
 */
class FakeRafClock {
  nowMs = 0;
  #pending = new Map<number, FrameRequestCallback>();
  #nextId = 1;
  #periodsMs: number[];
  #frame = 0;

  constructor(periodsMs: number[]) {
    this.#periodsMs = periodsMs;
    vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback): number => {
      const id = this.#nextId++;
      this.#pending.set(id, callback);
      return id;
    });
    vi.stubGlobal("cancelAnimationFrame", (id: number): void => {
      this.#pending.delete(id);
    });
  }

  advance(frames: number): void {
    for (let i = 0; i < frames; i++) {
      this.nowMs += this.#periodsMs[this.#frame % this.#periodsMs.length];
      this.#frame++;
      const due = Array.from(this.#pending.values());
      this.#pending.clear();
      for (const callback of due) callback(this.nowMs);
    }
  }
}

function intervalsOf(timestamps: number[]): number[] {
  return timestamps.slice(1).map((value, i) => value - timestamps[i]);
}

describe("RafThrottle", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("holds the full cap on a 240 Hz display, where the cap's period is an exact vsync multiple", () => {
    // 4 vsyncs at 240 Hz is 16.6667 ms - bit-for-bit `1000 / 60`. Real timestamps jitter under it,
    // so a strict `>= 1000 / cap` gate waits a 5th vsync and the scene runs at 48 fps.
    const clock = new FakeRafClock([4.15, 4.18]);
    const runs: number[] = [];
    const throttle = new RafThrottle(
      (now) => runs.push(now),
      () => 60,
    );
    throttle.start();
    clock.advance(40);
    throttle.stop();

    expect(runs).toHaveLength(10);
    for (const interval of intervalsOf(runs)) {
      expect(interval).toBeGreaterThan(16);
      expect(interval).toBeLessThan(17.5);
    }
  });

  it("runs every frame on a 60 Hz display", () => {
    const clock = new FakeRafClock([16.66, 16.68]);
    const runs: number[] = [];
    const throttle = new RafThrottle(
      (now) => runs.push(now),
      () => 60,
    );
    throttle.start();
    clock.advance(12);
    throttle.stop();

    expect(runs).toHaveLength(12);
  });

  it("never exceeds the cap by more than the scheduling tolerance on a 144 Hz display", () => {
    const clock = new FakeRafClock([6.94, 6.95]);
    const runs: number[] = [];
    const throttle = new RafThrottle(
      (now) => runs.push(now),
      () => 60,
    );
    throttle.start();
    clock.advance(30);
    throttle.stop();

    const floorMs = 1000 / 60 - SCHEDULING_TOLERANCE_MS;
    for (const interval of intervalsOf(runs)) {
      expect(interval).toBeGreaterThanOrEqual(floorMs);
    }
    expect(runs).toHaveLength(10);
  });

  it("schedules nothing more once stopped", () => {
    const clock = new FakeRafClock([4.15, 4.18]);
    const runs: number[] = [];
    const throttle = new RafThrottle(
      (now) => runs.push(now),
      () => 60,
    );
    throttle.start();
    clock.advance(8);
    const before = runs.length;
    throttle.stop();
    clock.advance(40);

    expect(throttle.isRunning).toBe(false);
    expect(runs).toHaveLength(before);
  });
});
