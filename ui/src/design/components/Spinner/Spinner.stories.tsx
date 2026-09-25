import { withTheme } from "../../../../.ladle/decorators";
import { Spinner } from "./Spinner";

export default { title: "Spinner" };

export const Sizes = () => (
  <div style={{ display: "flex", alignItems: "center", gap: "1rem" }}>
    <Spinner size="sm" />
    <Spinner size="md" />
    <Spinner size="lg" />
  </div>
);
Sizes.decorators = [withTheme("arcane")];

export const InlineWithButton = () => (
  <button type="button" style={{ display: "inline-flex", alignItems: "center", gap: "0.5rem" }}>
    <Spinner size="sm" />
    Saving...
  </button>
);
InlineWithButton.decorators = [withTheme("arcane")];

export const ReducedMotion = () => (
  <div style={{ display: "flex", flexDirection: "column", gap: "1rem" }}>
    <p style={{ color: "var(--au-color-text-secondary)" }}>
      `Spinner` reads the live `prefers-reduced-motion` media query via `usePrefersReducedMotion` -
      toggle your browser's "Emulate CSS media feature prefers-reduced-motion" rendering setting to
      see the ring below stop rotating.
    </p>
    <Spinner size="lg" />
  </div>
);
ReducedMotion.decorators = [withTheme("arcane")];

export const Hologram = () => <Spinner size="lg" />;
Hologram.decorators = [withTheme("hologram")];

export const HighContrast = () => <Spinner size="lg" />;
HighContrast.decorators = [withTheme("high-contrast")];
