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

export const Hologram = () => <TimeSeries data={data} series={series} showLegend />;
Hologram.decorators = [withTheme("hologram")];

export const HighContrast = () => <TimeSeries data={data} series={series} showAxes />;
HighContrast.decorators = [withTheme("high-contrast")];

export const Empty = () => <TimeSeries data={[[], []]} series={[{ label: "CPU" }]} empty />;
Empty.decorators = [withTheme("arcane")];
