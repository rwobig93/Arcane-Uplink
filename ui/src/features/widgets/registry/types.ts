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
  /**
   * The smallest usable size for this kind - below it, tiles get clipped
   * (a row layout with `overflow: hidden`) rather than shrunk. A new widget
   * is created at exactly this size (`defaultSize` must be `>= minSize`),
   * and the host enforces it live via `min_inner_size` plus a resize clamp.
   * Rust never inspects `kind` to derive this - it is threaded across as
   * plain numbers on the widget's stored config, set once at creation.
   */
  minSize: { width: number; height: number };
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
