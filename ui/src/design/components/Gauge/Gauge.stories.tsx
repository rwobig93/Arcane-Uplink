import { withTheme } from "../../../../.ladle/decorators";
import { Gauge } from "./Gauge";

export default { title: "Gauge" };

export const Arcane = () => <Gauge value={72} label="MEM" status="info" />;
Arcane.decorators = [withTheme("arcane")];

export const Hologram = () => <Gauge value={38} label="MEM" status="info" />;
Hologram.decorators = [withTheme("hologram")];

export const HighContrast = () => <Gauge value={91} label="MEM" status="danger" />;
HighContrast.decorators = [withTheme("high-contrast")];

export const Loading = () => <Gauge value={0} label="MEM" loading />;
Loading.decorators = [withTheme("arcane")];
