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
