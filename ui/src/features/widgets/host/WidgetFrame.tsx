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
 * Chrome for a frameless widget window: a drag handle, eight resize edges
 * and a close button. Closing only closes the window - the widget stays on
 * the Widgets page and can be reopened there.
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
    <div className="au-widget-frame">
      <div className="au-widget-frame__handle" onMouseDown={startDrag} aria-label={`Move ${title}`}>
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
