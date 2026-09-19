import type { WidgetTypeModule } from "./types";
import { WidgetTypeRegistry } from "./WidgetTypeRegistry";

export { WidgetTypeRegistry } from "./WidgetTypeRegistry";
export type * from "./types";

/**
 * Every widget type under `bodies/<kind>/index.ts(x)`. Extension point for 6-14:
 * add a folder exporting `widgetType`, no edit here.
 */
export const widgetTypes = WidgetTypeRegistry.fromModules(
  import.meta.glob<WidgetTypeModule>("../bodies/*/index.{ts,tsx}", { eager: true }),
);
