import type { ComponentType } from "react";

import type { WidgetFeedState, WidgetView } from "../lib/types";

export interface WidgetBodyProps {
  widget: WidgetView;
  feed: WidgetFeedState;
}

export interface WidgetSettingsEditorProps {
  widget: WidgetView;
  /** Persists and pushes the new settings to the widget window. */
  onChange: (settings: unknown) => void;
}

/**
 * One widget type. Each lives in `ui/src/features/widgets/bodies/<kind>/index.ts(x)`
 * and exports `widgetType`; the registry discovers it, so adding a type is adding a folder.
 */
export interface WidgetTypeDefinition {
  /** Stored in the config; lowercase letters, digits and `-` (checked by Rust). */
  kind: string;
  label: string;
  description: string;
  defaultSize: { width: number; height: number };
  /** Initial `settings` for a new widget of this type. */
  defaultSettings: unknown;
  /** Lower sorts first in pickers. */
  order: number;
  Body: ComponentType<WidgetBodyProps>;
  /** Optional per-widget settings UI on the Widgets page (e.g. 6-14's tile picker). */
  SettingsEditor?: ComponentType<WidgetSettingsEditorProps>;
}

export interface WidgetTypeModule {
  widgetType: WidgetTypeDefinition;
}
