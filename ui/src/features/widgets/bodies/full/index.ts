import type { WidgetTypeDefinition } from "../../registry/types";
import { FullBody } from "./FullBody";
import { FullSettingsEditor } from "./FullSettingsEditor";

export const widgetType: WidgetTypeDefinition = {
  kind: "full",
  label: "Full strip",
  description: "A horizontal strip of CPU, memory, GPU, network and drive tiles",
  defaultSize: { width: 720, height: 110 },
  defaultSettings: { tiles: null },
  order: 100,
  Body: FullBody,
  SettingsEditor: FullSettingsEditor,
};
