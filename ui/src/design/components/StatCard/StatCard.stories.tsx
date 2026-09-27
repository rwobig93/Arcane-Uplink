import { withTheme } from "../../../../.ladle/decorators";
import { StatCard } from "./StatCard";

export default { title: "StatCard" };

export const Arcane = () => (
  <StatCard
    label="CPU Load"
    value="42"
    unit="%"
    trend={{ direction: "up", label: "3% / min" }}
    glow
    status="info"
  />
);
Arcane.decorators = [withTheme("arcane")];

export const Hologram = () => (
  <StatCard
    label="CPU Load"
    value="42"
    unit="%"
    trend={{ direction: "down", label: "1% / min" }}
    glow
    status="info"
  />
);
Hologram.decorators = [withTheme("hologram")];

export const HighContrast = () => (
  <StatCard label="CPU Load" value="42" unit="%" trend={{ direction: "flat" }} status="warning" />
);
HighContrast.decorators = [withTheme("high-contrast")];

export const Loading = () => <StatCard label="CPU Load" loading />;
Loading.decorators = [withTheme("arcane")];

export const Danger = () => <StatCard label="Disk Errors" value="17" status="danger" />;
Danger.decorators = [withTheme("arcane")];

// 19-1: a short primary value with a longer figure moved to `detail`, next
// to a bare short-value card with no detail at all - the shared min-height
// in `statCard.css` is what makes both read at the same height.
export const WithDetail = () => (
  <div style={{ display: "grid", gridTemplateColumns: "repeat(2, 200px)", gap: "12px" }}>
    <StatCard label="Memory" value="50%" detail="8.0 / 16.0 GB" status="success" />
    <StatCard label="CPU" value="45%" status="success" />
  </div>
);
WithDetail.decorators = [withTheme("arcane")];

// Regression coverage for a long value stretching the card's row (see
// `ui/src/design/components/StatCard/statCard.css`'s `.au-stat-card__value`
// nowrap/ellipsis rule): a pathologically long value next to a short one,
// both rendered at the same fixed track width, should read at the same
// height - the long one ellipsis-truncates instead of wrapping, with the
// full value one hover away via its `title` attribute.
export const LongValueOverflow = () => (
  <div style={{ display: "grid", gridTemplateColumns: "repeat(2, 200px)", gap: "12px" }}>
    <StatCard label="Memory" value="12.3 / 32.0 GB" status="info" />
    <StatCard
      label="Memory"
      value="1234567.8 / 9876543.2 GB (pathologically long reading)"
      status="info"
    />
  </div>
);
LongValueOverflow.decorators = [withTheme("arcane")];
