import { withTheme } from "../../../../.ladle/decorators";
import { Panel } from "./Panel";

export default { title: "Panel" };

export const Arcane = () => (
  <Panel title="Reactor Status" glow>
    <p>Core temperature nominal.</p>
  </Panel>
);
Arcane.decorators = [withTheme("arcane")];

export const Hologram = () => (
  <Panel title="Reactor Status" glow>
    <p>Core temperature nominal.</p>
  </Panel>
);
Hologram.decorators = [withTheme("hologram")];

export const HighContrast = () => (
  <Panel title="Reactor Status">
    <p>Core temperature nominal.</p>
  </Panel>
);
HighContrast.decorators = [withTheme("high-contrast")];

export const Empty = () => <Panel title="No Data" />;
Empty.decorators = [withTheme("arcane")];
