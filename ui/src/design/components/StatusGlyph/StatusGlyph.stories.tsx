import { withTheme } from "../../../../.ladle/decorators";
import { StatusGlyph } from "./StatusGlyph";

export default { title: "StatusGlyph" };

const All = () => (
  <div style={{ display: "flex", flexDirection: "column", gap: "0.5rem" }}>
    <StatusGlyph tone="success" label="Online" pulse />
    <StatusGlyph tone="warning" label="Degraded" />
    <StatusGlyph tone="danger" label="Offline" />
    <StatusGlyph tone="info" label="Info" />
    <StatusGlyph tone="neutral" label="Unknown" />
  </div>
);

export const Arcane = () => <All />;
Arcane.decorators = [withTheme("arcane")];

export const Hologram = () => <All />;
Hologram.decorators = [withTheme("hologram")];

export const HighContrast = () => <All />;
HighContrast.decorators = [withTheme("high-contrast")];
