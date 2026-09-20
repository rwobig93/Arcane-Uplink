import { withTheme } from "../../../../.ladle/decorators";
import { Tooltip } from "./Tooltip";

export default { title: "Tooltip" };

function Demo() {
  return (
    <div style={{ display: "flex", gap: "2rem", padding: "3rem" }}>
      <Tooltip label="Overview">
        <button type="button" aria-label="Overview">
          ◈
        </button>
      </Tooltip>
      <Tooltip label="Resources">
        <button type="button" aria-label="Resources">
          ▤
        </button>
      </Tooltip>
      <Tooltip label="Settings">
        <button type="button" aria-label="Settings">
          ⚙
        </button>
      </Tooltip>
    </div>
  );
}

export const Arcane = () => <Demo />;
Arcane.decorators = [withTheme("arcane")];

export const Hologram = () => <Demo />;
Hologram.decorators = [withTheme("hologram")];

export const HighContrast = () => <Demo />;
HighContrast.decorators = [withTheme("high-contrast")];
