import { withTheme } from "../../../../.ladle/decorators";
import { Tabs } from "./Tabs";

export default { title: "Tabs" };

const items = [
  { id: "overview", label: "Overview", content: <p>Overview content.</p> },
  { id: "logs", label: "Logs", content: <p>Logs content.</p> },
  { id: "disabled", label: "Locked", content: <p>n/a</p>, disabled: true },
];

export const Arcane = () => <Tabs items={items} />;
Arcane.decorators = [withTheme("arcane")];

export const Hologram = () => <Tabs items={items} />;
Hologram.decorators = [withTheme("hologram")];

export const HighContrast = () => <Tabs items={items} />;
HighContrast.decorators = [withTheme("high-contrast")];
