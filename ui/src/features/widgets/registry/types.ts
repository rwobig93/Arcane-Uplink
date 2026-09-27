import type { ComponentType } from "react";

import type { generated } from "../../../app/ipc/pillars";
import type { WidgetFeedState, WidgetView } from "../lib/types";
import type { TileValue } from "../lib/tiles";

type ResourceSnapshot = generated.resources.ResourceSnapshot;

export interface WidgetBodyProps {
  widget: WidgetView;
  feed: WidgetFeedState;
}

export interface WidgetSettingsEditorProps {
  widget: WidgetView;
  /** Persists and pushes the new settings to the widget window. */
  onChange: (settings: unknown) => void;
  /**
   * The live feed's current snapshot, or `null` before the first one has arrived - for
   * discovering currently-plugged-in drives as picker OPTIONS (17-8 Defect 1). A single
   * `useWidgetFeed()` call on the Widgets page itself (`index.tsx`) supplies this to every
   * editor, rather than each editor opening its own subscription (the original defect: N widgets
   * meant N independent `widgets://feed` listeners plus N `widgets_feed_latest` round trips, kept
   * open even while the editor's `Disclosure` was collapsed). Deliberately NOT used for a tile's
   * PREVIEW value - that reads a static fixture (`lib/exampleSnapshot.ts`) instead, so a widget's
   * config-time preview needs no live data and no IPC at all.
   */
  driveSnapshot: ResourceSnapshot | null;
}

/** Props every per-type tile preview component (`TilePickerCapability.Preview`) receives. */
export interface TilePreviewProps {
  tile: TileValue;
  /** The widget's own `TileWidgetSettings.chartScale`, forwarded as-is - a strip preview needs it
   * (it affects `Tile`'s percent y-axis); a ring preview has no y-axis for it to affect. */
  chartScale: "dynamic" | "absolute" | undefined;
}

/**
 * A tile-based type's settings-editor affordances (17-8), read by the shared
 * `TileSettingsEditor` picker instead of that shared code special-casing any one `kind`:
 *
 * - `Preview` renders one selected tile matching this type's ACTUAL presentation (Defect 2) -
 *   `full`/`compact-*` show the real `Tile` strip look at their real size, `gauges` shows a real
 *   `Gauge` ring - so the config-time preview stops defaulting to the tile-strip look for every
 *   type regardless of what it actually renders in production.
 * - `percentTilesOnly` restricts the ids the picker OFFERS (`availableTileIds`) to percent-shaped
 *   ones (`isPercentTileId`) - the picker-side half of 17-7's gauges invariant: the picker must
 *   never offer a tile the body would silently drop.
 * - `chartScaleApplies` hides the chart-scale control (Defect 3) for a type whose preview has no
 *   y-axis for it to affect (`chartScale` only ever changes `Tile`'s percent y-range) - `false`
 *   for gauges, `true` for every tile-strip type.
 * - `previewSize` is the exact box `TileSettingsEditor` renders `Preview` into (19-6). It must be
 *   large enough to contain what THIS type's `Preview` actually draws - a tile-strip preview's
 *   real `.au-widget-tile--full`/`--compact` `min-width` (`tiles.css`), or a `Gauge` ring's own
 *   fixed pixel size - not a single value shared across every type. A box picked without regard to
 *   the real min-width/fixed size is exactly 19-6's defect: a `min-width` (or a `Gauge`'s inline
 *   pixel `width`/`height`) always wins over a smaller box, so the preview spills into whatever
 *   sits next to it.
 *
 * A type with no tile picker at all (`per-core`) simply has no `tilePicker` - not every
 * `WidgetTypeDefinition` uses `TileSettingsEditor`.
 */
export interface TilePickerCapability {
  Preview: ComponentType<TilePreviewProps>;
  percentTilesOnly: boolean;
  chartScaleApplies: boolean;
  previewSize: { width: number; height: number };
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
  /**
   * Recomputes the live minimum from the widget's CURRENT `settings`, for
   * kinds whose true floor depends on user-configured content rather than
   * just the type's fixed default (e.g. a tile-based kind whose picker lets
   * the user select more tiles than `minSize` was derived from - see
   * `bodies/full/index.ts`/`bodies/compact-horizontal/index.ts`). Absent for
   * kinds whose `minSize` is always correct as-is.
   *
   * `WidgetHost` calls this whenever the widget's own config (settings)
   * changes - including right after the window opens, since a reopened
   * widget's persisted settings can already exceed the assumption `minSize`
   * was created from - and pushes the result live via `Window.setMinSize`,
   * nudging the window's actual size up to it if needed (`setMinSize` only
   * constrains future resizes, it does not grow an existing window). The
   * result is never allowed to undercut `minSize` itself - only ever raises
   * the floor, never lowers it below the type's own static default.
   */
  liveMinSize?: (settings: unknown) => { width: number; height: number };
  /** Initial `settings` for a new widget of this type. */
  defaultSettings: unknown;
  /** Lower sorts first in pickers. */
  order: number;
  Body: ComponentType<WidgetBodyProps>;
  /** Optional per-widget settings UI on the Widgets page (e.g. 6-14's tile picker). */
  SettingsEditor?: ComponentType<WidgetSettingsEditorProps>;
  /** Present for every type whose `SettingsEditor` is (or wraps) the shared `TileSettingsEditor` -
   * see `TilePickerCapability`'s doc. */
  tilePicker?: TilePickerCapability;
}

export interface WidgetTypeModule {
  widgetType: WidgetTypeDefinition;
}
