import type { WidgetTypeDefinition } from "../../registry/types";
import { CompactHorizontalBody } from "./CompactHorizontalBody";
import { CompactHorizontalSettingsEditor } from "./CompactHorizontalSettingsEditor";

export const widgetType: WidgetTypeDefinition = {
  kind: "compact-horizontal",
  label: "Compact (horizontal)",
  description: "A single row of key values with tiny sparklines",
  defaultSize: { width: 320, height: 64 },
  defaultSettings: { tiles: null },
  order: 110,
  Body: CompactHorizontalBody,
  SettingsEditor: CompactHorizontalSettingsEditor,
};
