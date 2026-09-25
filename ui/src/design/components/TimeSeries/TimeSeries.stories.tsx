import { withTheme } from "../../../../.ladle/decorators";
import { TimeSeries } from "./TimeSeries";
import { pointCountFromPixelWidth } from "./pointCountFromPixelWidth";

export default { title: "TimeSeries" };

const pointCount = pointCountFromPixelWidth(360, { minPxPerPoint: 3, maxPoints: 240 });
const x = Array.from({ length: pointCount }, (_, i) => i);
const y1 = x.map((i) => 50 + 30 * Math.sin(i / 10));
const y2 = x.map((i) => 40 + 20 * Math.cos(i / 8));
const data: [number[], number[], number[]] = [x, y1, y2];
const series = [{ label: "CPU" }, { label: "Memory" }];

export const Arcane = () => <TimeSeries data={data} series={series} />;
Arcane.decorators = [withTheme("arcane")];

/** Legend on, default cursor on - hover the chart to see the footer switch from static labels to
 * live per-series values, reading `u.legend.idx` via `hooks.setLegend`. The footer renders below
 * the chart host as its own row, not inside uPlot's native (now permanently disabled) legend
 * table, so it never overlaps whatever sits below this story's chart. */
export const Hologram = () => <TimeSeries data={data} series={series} showLegend />;
Hologram.decorators = [withTheme("hologram")];

export const HighContrast = () => <TimeSeries data={data} series={series} showAxes />;
HighContrast.decorators = [withTheme("high-contrast")];

/** Legend off, hover cursor still on (the new default) - proves a caller can get a hover readout
 * without paying for the legend footer's layout space, the combination the old
 * `cursor: { show: !showLegend ? false : true }` wiring made impossible. */
export const LegendOffCursorOn = () => <TimeSeries data={data} series={series} />;
LegendOffCursorOn.decorators = [withTheme("arcane")];

/** Legend on, hover cursor explicitly off - the previously-impossible other half of the same
 * decoupling: a static legend footer with no crosshair/cursor readout. */
export const LegendOnCursorOff = () => (
  <TimeSeries data={data} series={series} showLegend showCursor={false} />
);
LegendOnCursorOff.decorators = [withTheme("arcane")];

export const Empty = () => <TimeSeries data={[[], []]} series={[{ label: "CPU" }]} empty />;
Empty.decorators = [withTheme("arcane")];
