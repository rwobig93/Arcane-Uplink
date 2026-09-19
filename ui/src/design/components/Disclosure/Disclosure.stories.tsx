import { useState } from "react";

import { withTheme } from "../../../../.ladle/decorators";
import { Disclosure } from "./Disclosure";

export default { title: "Disclosure" };

function ExpandedByDefault() {
  const [open, setOpen] = useState(true);
  return (
    <Disclosure title="Memory" open={open} onToggle={setOpen}>
      <p>Memory used, swap used.</p>
    </Disclosure>
  );
}

function CollapsedByDefault() {
  const [open, setOpen] = useState(false);
  return (
    <Disclosure title="CPU cores" open={open} onToggle={setOpen}>
      <p>Core 0, Core 1, Core 2, Core 3.</p>
    </Disclosure>
  );
}

export const Arcane = () => (
  <div style={{ display: "flex", flexDirection: "column", gap: "1rem" }}>
    <ExpandedByDefault />
    <CollapsedByDefault />
  </div>
);
Arcane.decorators = [withTheme("arcane")];

export const Hologram = () => <ExpandedByDefault />;
Hologram.decorators = [withTheme("hologram")];

export const HighContrast = () => <CollapsedByDefault />;
HighContrast.decorators = [withTheme("high-contrast")];
