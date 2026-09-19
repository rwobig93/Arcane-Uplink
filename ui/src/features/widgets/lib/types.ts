import type { ResourceSnapshot } from "../../../app/ipc/pillars/generated/resources";

/** Mirrors `ui/src-tauri/src/widgets/config.rs` `WidgetMode`. */
export type WidgetMode = "window" | "alwaysOnTop" | "onDesktop";

export const WIDGET_MODES: readonly WidgetMode[] = ["window", "alwaysOnTop", "onDesktop"];

export const WIDGET_MODE_LABELS: Record<WidgetMode, string> = {
  window: "Window",
  alwaysOnTop: "Always on top",
  onDesktop: "On desktop",
};

/** Logical pixels; `x`/`y` are `null` until the window has been placed once. */
export interface WidgetGeometry {
  x: number | null;
  y: number | null;
  width: number;
  height: number;
}

/** Mirrors `manager.rs` `WidgetView`. */
export interface WidgetView {
  id: string;
  kind: string;
  mode: WidgetMode;
  /** Mode in effect while open; `null` when closed. */
  effectiveMode: WidgetMode | null;
  /** Why `effectiveMode` differs from `mode`. */
  modeNote: string | null;
  open: boolean;
  geometry: WidgetGeometry;
  /** Type-specific settings, owned by the widget type (see `registry/`). */
  settings: unknown;
}

export interface ModeInfo {
  mode: WidgetMode;
  available: boolean;
  reason: string | null;
}

/** Mirrors `manager.rs` `WidgetsOverview`. */
export interface WidgetsOverview {
  keepOpenWhenMainClosed: boolean;
  /** Hidden from the tray menu. */
  hidden: boolean;
  widgets: WidgetView[];
  modes: ModeInfo[];
}

export type RouteSource = "agent" | "fallback";

/** Mirrors `broadcast.rs` `WidgetFeed` (the `widgets://feed` payload). */
export type WidgetFeedMessage =
  | { kind: "snapshot"; source: RouteSource; snapshot: ResourceSnapshot }
  | { kind: "degraded"; reason: string }
  | { kind: "error"; message: string };

/** What widget bodies render from. `snapshot` keeps the last good value while `problem` is set. */
export interface WidgetFeedState {
  snapshot: ResourceSnapshot | null;
  source: RouteSource | null;
  problem: string | null;
}
