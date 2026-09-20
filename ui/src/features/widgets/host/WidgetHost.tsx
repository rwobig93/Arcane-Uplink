import { useEffect } from "react";
import { useParams } from "react-router";

// Imported by path (not the `../../../design` barrel) so this window's
// script never statically pulls in the design system's effects layer
// (OGL) - see item 7-5.
import { ThemeProvider } from "../../../design/theme/ThemeProvider";
import { useUiStore } from "../../../app/store/uiStore";
import { useSharedUiStore } from "../hooks/useSharedUiStore";
import { useWidgetConfig } from "../hooks/useWidgetConfig";
import { widgetTypes } from "../registry";
import { WidgetFeedBody } from "./WidgetFeedBody";
import { WidgetFrame } from "./WidgetFrame";
import "../widgets.css";

const DOCUMENT_CLASS = "au-widget-document";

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
        <WidgetFrame title={title} expandable={expandable}>
          {content}
        </WidgetFrame>
      </div>
    </ThemeProvider>
  );
}
