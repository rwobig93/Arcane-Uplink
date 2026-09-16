import { withTheme } from "../../../../.ladle/decorators";
import { EmptyState } from "./EmptyState";

export default { title: "EmptyState" };

export const Arcane = () => (
  <EmptyState
    title="No Hosts Found"
    description="Add a host to begin monitoring."
    action={<button>Add Host</button>}
  />
);
Arcane.decorators = [withTheme("arcane")];

export const Hologram = () => <EmptyState title="No Alerts" description="Everything is quiet." />;
Hologram.decorators = [withTheme("hologram")];

export const HighContrast = () => (
  <EmptyState title="No Data" description="Nothing to display yet." />
);
HighContrast.decorators = [withTheme("high-contrast")];
