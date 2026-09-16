import { withTheme } from "../../../../.ladle/decorators";
import { ExportButtons } from "./ExportButtons";

export default { title: "ExportButtons" };

const All = () => (
  <div style={{ display: "flex", flexDirection: "column", gap: "1rem" }}>
    <ExportButtons label="inventory" onExportCsv={() => {}} onExportJson={() => {}} />
    <ExportButtons label="timeline" onExportCsv={() => {}} onExportJson={() => {}} disabled />
  </div>
);

export const Arcane = () => <All />;
Arcane.decorators = [withTheme("arcane")];

export const Hologram = () => <All />;
Hologram.decorators = [withTheme("hologram")];

export const HighContrast = () => <All />;
HighContrast.decorators = [withTheme("high-contrast")];
