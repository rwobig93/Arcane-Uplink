import { useRef, useState, type MouseEvent, type ReactNode } from "react";
import {
  currentMonitor,
  getCurrentWindow,
  PhysicalPosition,
  PhysicalSize,
  type Window,
} from "@tauri-apps/api/window";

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

/** The window's outer position and size, both physical pixels (matches `outerPosition`/`outerSize`). */
interface WindowGeometry {
  position: PhysicalPosition;
  size: PhysicalSize;
}

function primaryButton(event: MouseEvent): boolean {
  return event.button === 0;
}

/** Stops a mouse event reaching `.au-widget-frame`'s own drag/double-click handlers. */
function stopPropagation(event: MouseEvent): void {
  event.stopPropagation();
}

export interface WidgetFrameProps {
  title: string;
  /**
   * Whether double-clicking the frame toggles it between the monitor's
   * work-area width and its previous geometry. Only the full-strip widget
   * kind is wide enough for this to make sense - see `WidgetHost`.
   */
  expandable: boolean;
  children: ReactNode;
}

/**
 * Chrome for a frameless widget window: the whole background is the drag
 * handle (so tiles fill almost the entire window instead of a title bar),
 * eight resize edges, and a close button shown as a hover/focus overlay
 * rather than an always-on row. The close button stays in the tab order so
 * it's reachable without a mouse even though it's only visible on
 * hover/focus. Closing only closes the window - the widget stays on the
 * Widgets page and can be reopened there. `title` carries no visible text
 * (the user already knows which widget it is); it's the frame's accessible
 * name instead.
 */
export function WidgetFrame({ title, expandable, children }: WidgetFrameProps) {
  // Pre-expand geometry, kept only in this window's own memory - see item
  // 9-8: the Rust host persists whatever geometry the window ends up at
  // (`WindowEvent::Moved`/`Resized`) as the widget's normal size, so storing
  // "previous" there would let an expand overwrite it. The cost is that this
  // is lost if the window is closed and reopened while expanded; `isExpanded`
  // always starts `false` on a fresh mount, so a double-click right after
  // reopening captures the (already expanded) current geometry as "previous"
  // instead of fabricating a narrower one.
  const previousGeometryRef = useRef<WindowGeometry | null>(null);
  const [isExpanded, setIsExpanded] = useState(false);

  const startDrag = (event: MouseEvent) => {
    if (primaryButton(event)) void getCurrentWindow().startDragging();
  };
  const startResize = (direction: ResizeDirection) => (event: MouseEvent) => {
    if (!primaryButton(event)) return;
    event.stopPropagation();
    void getCurrentWindow().startResizeDragging(direction);
  };

  const restore = async () => {
    const previous = previousGeometryRef.current;
    if (!previous) {
      console.warn("au-widget-frame: no stored geometry to restore, leaving the window as-is");
      return;
    }
    const window = getCurrentWindow();
    await window.setPosition(previous.position);
    await window.setSize(previous.size);
    previousGeometryRef.current = null;
    setIsExpanded(false);
  };

  const expand = async () => {
    const monitor = await currentMonitor();
    if (!monitor) {
      console.warn("au-widget-frame: could not read the current monitor, leaving the window as-is");
      return;
    }
    const window = getCurrentWindow();
    const [position, size] = await Promise.all([window.outerPosition(), window.outerSize()]);
    previousGeometryRef.current = { position, size };
    await window.setPosition(new PhysicalPosition(monitor.workArea.position.x, position.y));
    await window.setSize(new PhysicalSize(monitor.workArea.size.width, size.height));
    setIsExpanded(true);
  };

  const toggleFullWidth = (event: MouseEvent) => {
    if (!expandable || !primaryButton(event)) return;
    void (isExpanded ? restore() : expand());
  };

  return (
    <div
      className="au-widget-frame"
      role="group"
      aria-label={title}
      onMouseDown={startDrag}
      onDoubleClick={toggleFullWidth}
    >
      <div className="au-widget-frame__overlay">
        <button
          type="button"
          className="au-widget-frame__close"
          aria-label="Close widget"
          onMouseDown={stopPropagation}
          onDoubleClick={stopPropagation}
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
          onDoubleClick={stopPropagation}
          aria-hidden="true"
        />
      ))}
    </div>
  );
}
