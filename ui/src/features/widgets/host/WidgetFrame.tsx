import type { MouseEvent, ReactNode } from "react";
import { getCurrentWindow, type Window } from "@tauri-apps/api/window";

type ResizeDirection = Parameters<Window["startResizeDragging"]>[0];

const RESIZE_EDGES: ReadonlyArray<[ResizeDirection, string]> = [
  ["North", "n"],
  ["South", "s"],
  ["East", "e"],
  ["West", "w"],
  ["NorthEast", "ne"],
  ["NorthWest", "nw"],
  ["SouthEast", "se"],
  ["SouthWest", "sw"],
];

function primaryButton(event: MouseEvent): boolean {
  return event.button === 0;
}

export interface WidgetFrameProps {
  title: string;
  children: ReactNode;
}

/**
 * Chrome for a frameless widget window: the whole background is the drag
 * handle (so tiles fill almost the entire window instead of a title bar),
 * eight resize edges, and a close button (with the title) shown as a
 * hover/focus overlay rather than an always-on row. The close button stays
 * in the tab order so it's reachable without a mouse even though it's only
 * visible on hover/focus. Closing only closes the window - the widget stays
 * on the Widgets page and can be reopened there.
 */
export function WidgetFrame({ title, children }: WidgetFrameProps) {
  const startDrag = (event: MouseEvent) => {
    if (primaryButton(event)) void getCurrentWindow().startDragging();
  };
  const startResize = (direction: ResizeDirection) => (event: MouseEvent) => {
    if (!primaryButton(event)) return;
    event.stopPropagation();
    void getCurrentWindow().startResizeDragging(direction);
  };

  return (
    <div className="au-widget-frame" onMouseDown={startDrag}>
      <div className="au-widget-frame__overlay">
        <span className="au-widget-frame__title">{title}</span>
        <button
          type="button"
          className="au-widget-frame__close"
          aria-label="Close widget"
          onMouseDown={(event) => event.stopPropagation()}
          onClick={() => void getCurrentWindow().close()}
        >
          ×
        </button>
      </div>
      <div className="au-widget-frame__body">{children}</div>
      {RESIZE_EDGES.map(([direction, edge]) => (
        <div
          key={edge}
          className={`au-widget-frame__edge au-widget-frame__edge--${edge}`}
          onMouseDown={startResize(direction)}
          aria-hidden="true"
        />
      ))}
    </div>
  );
}
