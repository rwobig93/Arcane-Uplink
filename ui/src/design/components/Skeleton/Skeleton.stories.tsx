import { withTheme } from "../../../../.ladle/decorators";
import { Skeleton } from "./Skeleton";

export default { title: "Skeleton" };

export const Block = () => <Skeleton variant="block" width={220} height={32} />;
Block.decorators = [withTheme("arcane")];

export const Text = () => <Skeleton variant="text" lines={4} />;
Text.decorators = [withTheme("arcane")];

export const Chart = () => <Skeleton variant="chart" />;
Chart.decorators = [withTheme("arcane")];

export const ReducedMotion = () => (
  <div style={{ display: "flex", flexDirection: "column", gap: "1rem" }}>
    <p style={{ color: "var(--au-color-text-secondary)" }}>
      `Skeleton` reads the live `prefers-reduced-motion` media query via `usePrefersReducedMotion` -
      toggle your browser's "Emulate CSS media feature prefers-reduced-motion" rendering setting to
      see the shimmer sweep below replaced by a static fill.
    </p>
    <Skeleton variant="block" width={220} height={32} />
    <Skeleton variant="text" lines={3} />
    <Skeleton variant="chart" />
  </div>
);
ReducedMotion.decorators = [withTheme("arcane")];

export const Hologram = () => <Skeleton variant="chart" />;
Hologram.decorators = [withTheme("hologram")];

export const HighContrast = () => <Skeleton variant="chart" />;
HighContrast.decorators = [withTheme("high-contrast")];
