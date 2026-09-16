import { withTheme } from "../../../../.ladle/decorators";
import { Badge } from "./Badge";

export default { title: "Badge" };

const All = () => (
  <div style={{ display: "flex", gap: "0.5rem" }}>
    <Badge>Neutral</Badge>
    <Badge tone="success">Online</Badge>
    <Badge tone="warning">Degraded</Badge>
    <Badge tone="danger">Offline</Badge>
    <Badge tone="info">Info</Badge>
  </div>
);

export const Arcane = () => <All />;
Arcane.decorators = [withTheme("arcane")];

export const Hologram = () => <All />;
Hologram.decorators = [withTheme("hologram")];

export const HighContrast = () => <All />;
HighContrast.decorators = [withTheme("high-contrast")];
