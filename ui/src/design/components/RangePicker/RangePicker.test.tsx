import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { axe } from "vitest-axe";

import { RangePicker } from "./RangePicker";

const IDS = ["5m", "1h", "24h", "7d", "30d", "1y"] as const;
type SampleId = (typeof IDS)[number];
const LABELS: Record<SampleId, string> = {
  "5m": "5m",
  "1h": "1h",
  "24h": "24h",
  "7d": "7d",
  "30d": "30d",
  "1y": "1y",
};

describe("RangePicker", () => {
  it("marks only the active id's button as aria-pressed", () => {
    render(
      <RangePicker
        ids={IDS}
        labels={LABELS}
        value="24h"
        onChange={() => {}}
        ariaLabel="History range"
      />,
    );
    for (const id of IDS) {
      expect(screen.getByRole("button", { name: LABELS[id] })).toHaveAttribute(
        "aria-pressed",
        id === "24h" ? "true" : "false",
      );
    }
  });

  it("calls onChange with the clicked id", () => {
    const onChange = vi.fn();
    render(
      <RangePicker
        ids={IDS}
        labels={LABELS}
        value="24h"
        onChange={onChange}
        ariaLabel="History range"
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "7d" }));
    expect(onChange).toHaveBeenCalledTimes(1);
    expect(onChange).toHaveBeenCalledWith("7d");
  });

  it("also works with a narrower id union with no cast, e.g. installs' 5-option EventRangeId shape", () => {
    const eventIds = ["5m", "1h", "24h", "7d", "30d"] as const;
    const eventLabels: Record<(typeof eventIds)[number], string> = {
      "5m": "5m",
      "1h": "1h",
      "24h": "24h",
      "7d": "7d",
      "30d": "30d",
    };
    const onChange = vi.fn();
    render(
      <RangePicker
        ids={eventIds}
        labels={eventLabels}
        value="1h"
        onChange={onChange}
        ariaLabel="Timeline range"
      />,
    );
    expect(screen.queryByRole("button", { name: "1y" })).toBeNull();
    expect(screen.getByRole("button", { name: "1h" })).toHaveAttribute("aria-pressed", "true");
  });

  /**
   * The bug this component fixes (14-3's plan Context): the four duplicate
   * copies it replaces set only `background: var(--au-color-background-panel)`
   * on the active button - the same colour the enclosing `Panel` already
   * paints behind it, so the selected state was invisible even though
   * `aria-pressed` was already correct. Assert the *resolved* CSSOM values
   * (not just class presence) differ across background, text colour and
   * weight, and that the active background is specifically not the exact
   * regression string, so this test only passes when the fix is real and
   * fails again if the active rule ever regresses to background-only.
   */
  it("gives the active button a resolved style genuinely distinct from the inactive buttons - background, text colour and weight, not colour alone", () => {
    render(
      <RangePicker
        ids={IDS}
        labels={LABELS}
        value="24h"
        onChange={() => {}}
        ariaLabel="History range"
      />,
    );
    const active = getComputedStyle(screen.getByRole("button", { name: "24h" }));
    const inactive = getComputedStyle(screen.getByRole("button", { name: "1h" }));

    // The exact original bug: active background equal to the bare panel token.
    expect(active.background).not.toBe("var(--au-color-background-panel)");
    expect(active.background).not.toBe(inactive.background);
    expect(active.color).not.toBe(inactive.color);
    expect(active.fontWeight).not.toBe(inactive.fontWeight);
  });

  it("has no automatically-detectable accessibility violations", async () => {
    const { container } = render(
      <RangePicker
        ids={IDS}
        labels={LABELS}
        value="24h"
        onChange={() => {}}
        ariaLabel="History range"
      />,
    );
    const results = await axe(container);
    expect(results.violations).toEqual([]);
  });
});
