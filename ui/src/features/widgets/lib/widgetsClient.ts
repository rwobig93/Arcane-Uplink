import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";

import type { WidgetFeedMessage, WidgetMode, WidgetsOverview, WidgetView } from "./types";

export const EVENT_WIDGET_FEED = "widgets://feed";
export const EVENT_WIDGET_CONFIG = "widgets://config";
export const EVENT_WIDGETS_CHANGED = "widgets://changed";

export interface AddWidgetRequest {
  kind: string;
  mode: WidgetMode;
  width: number;
  height: number;
  settings?: unknown;
}

/**
 * Typed wrapper over the `widgets_*` Tauri commands and events
 * (`ui/src-tauri/src/widgets/mod.rs`). Management calls are refused by Rust
 * unless they come from the main window.
 */
export class WidgetsClient {
  public static list(): Promise<WidgetsOverview> {
    return invoke("widgets_list");
  }

  public static get(id: string): Promise<WidgetView> {
    return invoke("widget_get", { id });
  }

  /** What a widget that just opened missed: the history seed and the last snapshot, oldest first. */
  public static replayFeed(): Promise<WidgetFeedMessage[]> {
    return invoke("widgets_feed_latest");
  }

  public static add(request: AddWidgetRequest): Promise<WidgetView> {
    return invoke("widgets_add", { ...request, settings: request.settings ?? null });
  }

  public static remove(id: string): Promise<void> {
    return invoke("widgets_remove", { id });
  }

  public static setOpen(id: string, open: boolean): Promise<WidgetView> {
    return invoke("widgets_set_open", { id, open });
  }

  public static setMode(id: string, mode: WidgetMode): Promise<WidgetView> {
    return invoke("widgets_set_mode", { id, mode });
  }

  public static setSettings(id: string, settings: unknown): Promise<WidgetView> {
    return invoke("widgets_set_settings", { id, settings });
  }

  public static setKeepOpen(enabled: boolean): Promise<void> {
    return invoke("widgets_set_keep_open", { enabled });
  }

  public static onFeed(handler: (message: WidgetFeedMessage) => void): Promise<UnlistenFn> {
    return listen<WidgetFeedMessage>(EVENT_WIDGET_FEED, (event) => handler(event.payload));
  }

  public static onChanged(handler: () => void): Promise<UnlistenFn> {
    return listen(EVENT_WIDGETS_CHANGED, () => handler());
  }

  /** Scoped to this window, so a widget only hears its own config pushes. */
  public static onOwnConfig(handler: (view: WidgetView) => void): Promise<UnlistenFn> {
    return getCurrentWebviewWindow().listen<WidgetView>(EVENT_WIDGET_CONFIG, (event) =>
      handler(event.payload),
    );
  }

  /** Normalises a command rejection (Rust returns plain strings) into a message. */
  public static errorMessage(error: unknown): string {
    if (typeof error === "string") return error;
    if (error instanceof Error) return error.message;
    return String(error);
  }
}
