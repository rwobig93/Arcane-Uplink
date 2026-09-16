import { describe, expect, it } from "vitest";

import { DOWNGRADE_SUSTAIN_MS, TierController, UPGRADE_SUSTAIN_MS } from "./TierController";

/** Small monotonic clock helper so tests read as a sequence of `clock.advance(ms)` steps. */
function makeClock() {
  let t = 0;
  return {
    advance(ms: number): number {
      t += ms;
      return t;
    },
  };
}

describe("TierController (FPS-hysteresis tier switching)", () => {
  it("starts at the tier passed to the constructor", () => {
    const controller = new TierController("reduced");
    expect(controller.currentTier).toBe("reduced");
  });

  it("does not downgrade on a brief FPS dip shorter than the sustain window", () => {
    const controller = new TierController("full");
    const clock = makeClock();
    controller.recordSample(30, clock.advance(1000));
    controller.recordSample(30, clock.advance(1000));
    // Recovers before crossing DOWNGRADE_SUSTAIN_MS (3000ms).
    const tier = controller.recordSample(60, clock.advance(500));
    expect(tier).toBe("full");
    expect(controller.currentTier).toBe("full");
  });

  it("downgrades exactly one tier after low FPS sustained past the downgrade window", () => {
    const controller = new TierController("full");
    const clock = makeClock();
    controller.recordSample(30, clock.advance(0));
    controller.recordSample(30, clock.advance(DOWNGRADE_SUSTAIN_MS - 1));
    expect(controller.currentTier).toBe("full");

    const tier = controller.recordSample(30, clock.advance(2));
    expect(tier).toBe("reduced");
  });

  it("downgrades one tier at a time even under continuously low FPS (no skipping to minimal in one step)", () => {
    const controller = new TierController("full");
    const clock = makeClock();
    controller.recordSample(20, clock.advance(0));
    controller.recordSample(20, clock.advance(DOWNGRADE_SUSTAIN_MS + 1));
    expect(controller.currentTier).toBe("reduced");

    // Immediately continuing low FPS starts a *new* sustain window, not an instant second downgrade.
    controller.recordSample(20, clock.advance(1));
    expect(controller.currentTier).toBe("reduced");
    controller.recordSample(20, clock.advance(DOWNGRADE_SUSTAIN_MS + 1));
    expect(controller.currentTier).toBe("minimal");
  });

  it("never downgrades below minimal", () => {
    const controller = new TierController("minimal");
    const tier = controller.recordSample(10, DOWNGRADE_SUSTAIN_MS + 1000);
    expect(tier).toBe("minimal");
  });

  it("does not upgrade until high FPS is sustained past the (longer) upgrade window", () => {
    const controller = new TierController("reduced");
    const clock = makeClock();
    controller.recordSample(60, clock.advance(0));
    controller.recordSample(60, clock.advance(UPGRADE_SUSTAIN_MS - 1));
    expect(controller.currentTier).toBe("reduced");

    const tier = controller.recordSample(60, clock.advance(2));
    expect(tier).toBe("full");
  });

  it("resets the upgrade streak if FPS dips into the hysteresis band before the window elapses", () => {
    const controller = new TierController("reduced");
    const clock = makeClock();
    controller.recordSample(60, clock.advance(0));
    controller.recordSample(60, clock.advance(UPGRADE_SUSTAIN_MS - 100));
    // Dips into the hysteresis band (between downgrade and upgrade thresholds) - not a downgrade,
    // but must reset the upgrade streak so it doesn't "bank" progress across the dip.
    controller.recordSample(50, clock.advance(10));
    controller.recordSample(60, clock.advance(UPGRADE_SUSTAIN_MS - 10));
    expect(controller.currentTier).toBe("reduced");
  });

  it("never upgrades above full", () => {
    const controller = new TierController("full");
    const tier = controller.recordSample(90, UPGRADE_SUSTAIN_MS + 1000);
    expect(tier).toBe("full");
  });

  it("setTier pins the tier immediately and clears in-flight streaks", () => {
    const controller = new TierController("full");
    controller.recordSample(20, 0);
    controller.setTier("minimal");
    expect(controller.currentTier).toBe("minimal");
    // A fresh low sample right after setTier should not instantly downgrade further
    // (streak was cleared, and minimal can't go lower anyway).
    expect(controller.recordSample(20, 1)).toBe("minimal");
  });
});
