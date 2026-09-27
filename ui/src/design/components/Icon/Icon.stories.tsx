import { withTheme } from "../../../../.ladle/decorators";
import { Icon, type IconName } from "./Icon";

export default { title: "Icon" };

const NAMES: IconName[] = [
  "overview",
  "resources",
  "installs",
  "network",
  "reachability",
  "alerts",
  "widgets",
  "settings",
  "about",
];

const gridStyle = {
  display: "flex",
  flexWrap: "wrap" as const,
  gap: "24px",
  color: "var(--au-color-accent-secondary)",
};

export const Set = () => (
  <div style={gridStyle}>
    {NAMES.map((name) => (
      <Icon key={name} name={name} size={28} />
    ))}
  </div>
);
Set.decorators = [withTheme("arcane")];

export const Collapsed = () => (
  <div style={gridStyle}>
    {NAMES.map((name) => (
      <Icon key={name} name={name} size={20} />
    ))}
  </div>
);
Collapsed.decorators = [withTheme("hologram")];
