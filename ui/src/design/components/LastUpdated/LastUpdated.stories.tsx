import { withTheme } from "../../../../.ladle/decorators";
import { LastUpdated } from "./LastUpdated";

export default { title: "LastUpdated" };

const NOW = Date.now();

const All = () => (
  <div style={{ display: "flex", flexDirection: "column", gap: "0.75rem" }}>
    <LastUpdated receivedAtMs={NOW - 5_000} />
    <LastUpdated receivedAtMs={NOW - 45_000} staleAfterMs={30_000} />
    <LastUpdated receivedAtMs={NOW - 5_000} serverTimestampMs={NOW - 6_500} staleAfterMs={30_000} />
    <LastUpdated receivedAtMs={null} />
  </div>
);

export const Arcane = () => <All />;
Arcane.decorators = [withTheme("arcane")];

export const Hologram = () => <All />;
Hologram.decorators = [withTheme("hologram")];

export const HighContrast = () => <All />;
HighContrast.decorators = [withTheme("high-contrast")];
