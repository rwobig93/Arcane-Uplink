import type { WidgetTypeDefinition } from "../../registry/types";
import { CompactVerticalBody } from "./CompactVerticalBody";
import { CompactVerticalSettingsEditor } from "./CompactVerticalSettingsEditor";

export const widgetType: WidgetTypeDefinition = {
  kind: "compact-vertical",
  label: "Compact (vertical)",
  description: "The same values stacked in a narrow column",
  defaultSize: { width: 140, height: 260 },
  defaultSettings: { tiles: null },
  order: 120,
  Body: CompactVerticalBody,
  SettingsEditor: CompactVerticalSettingsEditor,
};
