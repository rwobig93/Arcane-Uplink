import { render, screen } from "@testing-library/react";
import { axe } from "vitest-axe";
import { afterEach, describe, expect, it } from "vitest";

import { mockOffsetDimensions, restoreOffsetDimensions } from "../../../test/mockOffsetDimensions";
import { ThemeProvider } from "../../theme/ThemeProvider";
import { StatCard, type StatCardProps } from "./StatCard";
import statCardCss from "./statCard.css?raw";

// Pathologically long enough that, under the old CSS (no `white-space:
// nowrap`), it wrapped onto a second line and grew the card's height - the
// memory tile's real "<used> / <total> GB" shape (`overview/lib/tiles.ts`)
// stretched to an implausible reading, plus extra padding either side.
const LONG_VALUE = "1234567.8 / 9876543.2 GB (pathologically long reading)";
const SHORT_VALUE = "42";

function renderCard(props: StatCardProps) {
  return render(
    <ThemeProvider>
      <StatCard {...props} />
    </ThemeProvider>,
  );
}

describe("StatCard value overflow", () => {
  afterEach(() => {
    restoreOffsetDimensions();
  });

  it("never lets the value wrap: `.au-stat-card__value` is single-line, ellipsis-truncated CSS", () => {
    // The real regression guard: jsdom performs no layout (offsetHeight/
    // scrollHeight are always 0), so the only reliable way to prove a long
    // value cannot grow the card's height in this environment is to assert
    // the source rule that forbids wrapping in the first place - reverting
    // it is exactly what reproduces the bug (see the plan's revert-check).
    expect(statCardCss).toMatch(
      /\.au-stat-card__value\s*\{[^}]*white-space:\s*nowrap;[^}]*overflow:\s*hidden;[^}]*text-overflow:\s*ellipsis;/,
    );
  });

  it("keeps the rendered card the same height for a short and a pathologically long value", () => {
    // jsdom has no real layout engine (offsetHeight is always 0), so stub
    // it per `mockOffsetDimensions` - this proves the harness measures a
    // stable, non-zero height for both cards rather than two zeros that
    // would trivially "match" without exercising anything.
    mockOffsetDimensions(96, 200);

    const { container: shortContainer, unmount: unmountShort } = renderCard({
      label: "Memory",
      value: SHORT_VALUE,
    });
    const shortCard = shortContainer.querySelector(".au-stat-card") as HTMLElement;
    const shortHeight = shortCard.offsetHeight;
    unmountShort();

    const { container: longContainer, unmount: unmountLong } = renderCard({
      label: "Memory",
      value: LONG_VALUE,
    });
    const longCard = longContainer.querySelector(".au-stat-card") as HTMLElement;
    const longHeight = longCard.offsetHeight;
    unmountLong();

    expect(longHeight).toBe(shortHeight);
  });

  it("sets a title attribute with the full value when value is a string, so ellipsis truncation stays one hover away", () => {
    renderCard({ label: "Memory", value: LONG_VALUE });
    expect(screen.getByText(LONG_VALUE)).toHaveAttribute("title", LONG_VALUE);
  });

  it("omits the title attribute for a non-string value rather than rendering '[object Object]'", () => {
    const { container } = renderCard({ label: "Memory", value: <strong>42</strong> });
    const valueEl = container.querySelector(".au-stat-card__value") as HTMLElement;
    expect(valueEl).not.toHaveAttribute("title");
  });

  it("omits the title attribute for the '—' unknown-value fallback", () => {
    renderCard({ label: "Memory", value: undefined });
    const valueEl = screen.getByText("—");
    expect(valueEl).not.toHaveAttribute("title");
  });

  it("has zero axe violations", async () => {
    const { container } = renderCard({ label: "Memory", value: SHORT_VALUE, unit: "%" });
    const results = await axe(container);
    expect(results.violations).toEqual([]);
  });
});

describe("StatCard fit-to-width value text", () => {
  it("publishes a string value's character count as `--au-stat-card-chars`, for `statCard.css` to fit the font-size to", () => {
    const { container } = renderCard({ label: "Network", value: LONG_VALUE });
    const valueEl = container.querySelector(".au-stat-card__value") as HTMLElement;
    expect(valueEl.style.getPropertyValue("--au-stat-card-chars")).toBe(String(LONG_VALUE.length));
  });

  it("does not set `--au-stat-card-chars` for a non-string value, keeping the ellipsis fallback path", () => {
    const { container } = renderCard({ label: "Network", value: <strong>42</strong> });
    const valueEl = container.querySelector(".au-stat-card__value") as HTMLElement;
    expect(valueEl.style.getPropertyValue("--au-stat-card-chars")).toBe("");
  });

  it("does not set `--au-stat-card-chars` for the '—' unknown-value fallback", () => {
    const { container } = renderCard({ label: "Network", value: undefined });
    const valueEl = container.querySelector(".au-stat-card__value") as HTMLElement;
    expect(valueEl.style.getPropertyValue("--au-stat-card-chars")).toBe("");
  });

  // 17-12: the value and `.au-stat-card__unit` share one line, so the
  // fit-to-width calc must know the unit's length too, to reserve its
  // (unscaled) width. jsdom cannot evaluate `cqi`, so this only proves the
  // input reaches the DOM as a style property - not that the resulting
  // font-size actually fits, which needs a running build to measure.
  it("publishes a unit string's character count as `--au-stat-card-unit-chars`, for `statCard.css` to reserve its width", () => {
    const { container } = renderCard({ label: "Network", value: SHORT_VALUE, unit: "%" });
    const valueEl = container.querySelector(".au-stat-card__value") as HTMLElement;
    expect(valueEl.style.getPropertyValue("--au-stat-card-unit-chars")).toBe("1");
  });

  it("does not set `--au-stat-card-unit-chars` when there is no unit", () => {
    const { container } = renderCard({ label: "Network", value: SHORT_VALUE });
    const valueEl = container.querySelector(".au-stat-card__value") as HTMLElement;
    expect(valueEl.style.getPropertyValue("--au-stat-card-unit-chars")).toBe("");
  });

  it("references `--au-stat-card-unit-chars` in the fit-to-width calc, so a unit's width is reserved rather than assumed to be free - the CSS-source companion to the two tests above", () => {
    expect(statCardCss).toMatch(/font-size:\s*clamp\([^]*--au-stat-card-unit-chars[^]*\);/);
  });
});
