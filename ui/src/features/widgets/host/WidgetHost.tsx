import { useEffect, useRef } from "react";
import { useParams } from "react-router";
import { getCurrentWindow, LogicalSize } from "@tauri-apps/api/window";

// Imported by path (not the `../../../design` barrel) so this window's
// script never statically pulls in the design system's effects layer
// (OGL) - see item 7-5.
import { ThemeProvider } from "../../../design/theme/ThemeProvider";
import { useUiStore } from "../../../app/store/uiStore";
import { useSharedUiStore } from "../hooks/useSharedUiStore";
import { useWidgetConfig, type WidgetConfigState } from "../hooks/useWidgetConfig";
import { widgetTypes } from "../registry";
import { WidgetFeedBody } from "./WidgetFeedBody";
import { WidgetFrame } from "./WidgetFrame";
import "../widgets.css";

const DOCUMENT_CLASS = "au-widget-document";

/** `{width,height}` as a stable key, so a recompute that lands on the same
 * floor as last time skips the round trip to the window entirely. */
function sizeKey(size: { width: number; height: number }): string {
  return `${size.width}x${size.height}`;
}

/**
 * Pushes a newly-computed minimum size live to this window
 * (`WidgetTypeDefinition.liveMinSize`, see `registry/types.ts`) and nudges
 * the window's actual size up to it when it is currently smaller -
 * `Window.setMinSize` only constrains future resizes, it never grows an
 * existing window on its own.
 */
async function applyLiveMinSize(minWidth: number, minHeight: number): Promise<void> {
  const window = getCurrentWindow();
  await window.setMinSize(new LogicalSize(minWidth, minHeight));
  const [scale, outer] = await Promise.all([window.scaleFactor(), window.outerSize()]);
  const logical = outer.toLogical(scale);
  if (logical.width < minWidth || logical.height < minHeight) {
    await window.setSize(
      new LogicalSize(Math.max(logical.width, minWidth), Math.max(logical.height, minHeight)),
    );
  }
}

/**
 * Recomputes and pushes the widget's live minimum size whenever its config
 * is (re)loaded - on every open, including a reopen after a restart whose
 * persisted settings already exceed the type's static `minSize` assumption,
 * and on every settings change pushed while the window stays open. A no-op
 * for kinds without `liveMinSize` (most kinds - their `minSize` is already
 * always correct). The live result is floored against the type's own
 * static `minSize` so a recompute can only raise the enforced minimum,
 * never lower it below the type's default.
 */
function useLiveMinSize(config: WidgetConfigState): void {
  const lastApplied = useRef<string | null>(null);

  useEffect(() => {
    if (config.status !== "ready") return;
    const type = widgetTypes.get(config.widget.kind);
    if (!type?.liveMinSize) return;
    const live = type.liveMinSize(config.widget.settings);
    const floor = {
      width: Math.max(type.minSize.width, live.width),
      height: Math.max(type.minSize.height, live.height),
    };
    const key = sizeKey(floor);
    if (lastApplied.current === key) return;
    lastApplied.current = key;
    void applyLiveMinSize(floor.width, floor.height).catch((error: unknown) => {
      console.warn("au-widget-host: could not push the live minimum size", error);
    });
  }, [config]);
}

/**
 * `/widget/:id` - the content of one `widget-<id>` window. Mounted outside
 * the app shell (no titlebar, sidebar or ambient effects layer) to keep each
 * widget within its own budget; data comes only from the shared broadcast,
 * which `WidgetFeedBody` subscribes to below the frame so a tick never
 * re-renders this component or the frame chrome.
 */
export default function WidgetHost() {
  const { id } = useParams();
  const themeId = useUiStore((s) => s.themeId);
  const config = useWidgetConfig(id);
  useSharedUiStore();
  useLiveMinSize(config);

  // Lets the transparent window show through the page background.
  useEffect(() => {
    document.documentElement.classList.add(DOCUMENT_CLASS);
    return () => document.documentElement.classList.remove(DOCUMENT_CLASS);
  }, []);

  let title = "Widget";
  // Only the full-strip kind is wide enough for the double-click width toggle to make sense.
  let expandable = false;
  let content;
  if (config.status === "loading") {
    content = <p className="au-widget-host__message">Loading...</p>;
  } else if (config.status === "error") {
    content = <p className="au-widget-host__message">{config.message}</p>;
  } else {
    const type = widgetTypes.get(config.widget.kind);
    if (type) {
      title = type.label;
      expandable = type.kind === "full";
      content = <WidgetFeedBody widget={config.widget} Body={type.Body} />;
    } else {
      content = (
        <p className="au-widget-host__message">Unknown widget type "{config.widget.kind}"</p>
      );
    }
  }

  return (
    <ThemeProvider themeId={themeId}>
      <div className="au-widget-host">
        <WidgetFrame id={id ?? ""} title={title} expandable={expandable}>
          {content}
        </WidgetFrame>
      </div>
    </ThemeProvider>
  );
}
