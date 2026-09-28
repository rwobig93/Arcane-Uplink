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

/** `localStorage` key for one widget's pre-expand ("normal") geometry - see
 * `readStoredNormalGeometry`. */
function expandStorageKey(id: string): string {
  return `au-widget-expand:${id}`;
}

/**
 * The widget's pre-expand geometry, if it is currently expanded - persisted
 * to `localStorage`, which widget windows share with the main window and
 * with each other (see `useSharedUiStore`'s own doc comment), and which
 * survives an app restart (unlike a plain `useRef`, which starts empty on
 * every fresh mount). Malformed or missing storage reads as "not expanded"
 * rather than throwing - the toggle simply behaves as if never expanded.
 */
function readStoredNormalGeometry(id: string): WindowGeometry | null {
  try {
    const raw = localStorage.getItem(expandStorageKey(id));
    if (!raw) return null;
    const parsed = JSON.parse(raw) as { x: number; y: number; width: number; height: number };
    if (
      typeof parsed.x !== "number" ||
      typeof parsed.y !== "number" ||
      typeof parsed.width !== "number" ||
      typeof parsed.height !== "number"
    ) {
      return null;
    }
    return {
      position: new PhysicalPosition(parsed.x, parsed.y),
      size: new PhysicalSize(parsed.width, parsed.height),
    };
  } catch {
    return null;
  }
}

function writeStoredNormalGeometry(id: string, geometry: WindowGeometry): void {
  localStorage.setItem(
    expandStorageKey(id),
    JSON.stringify({
      x: geometry.position.x,
      y: geometry.position.y,
      width: geometry.size.width,
      height: geometry.size.height,
    }),
  );
}

function clearStoredNormalGeometry(id: string): void {
  localStorage.removeItem(expandStorageKey(id));
}

export interface WidgetFrameProps {
  /** This widget's id - keys the pre-expand geometry persisted across a
   * restart (see `readStoredNormalGeometry`). */
  id: string;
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
export function WidgetFrame({ id, title, expandable, children }: WidgetFrameProps) {
  // Pre-expand geometry. The Rust host persists whatever geometry the window
  // ends up at (`WindowEvent::Moved`/`Resized`) as the widget's normal size
  // unconditionally - it has no concept of "this move was an expand, keep
  // the OTHER geometry as normal" - so an expand-then-restart would persist
  // the EXPANDED size as if it were normal, stranding the widget with no way
  // back. `localStorage` (shared across every window, survives a restart -
  // see `readStoredNormalGeometry`) is the source of truth for "am I
  // currently expanded, and if so what do I restore to"; `previousGeometryRef`
  // mirrors it as a same-session fast path so `restore()` never needs an
  // async read on the common (same-session) toggle.
  // Computed once up front (not read back from the ref) so neither hook's
  // initial-value argument accesses `.current` during render.
  const initialGeometry = expandable ? readStoredNormalGeometry(id) : null;
  const previousGeometryRef = useRef<WindowGeometry | null>(initialGeometry);
  const [isExpanded, setIsExpanded] = useState(initialGeometry !== null);

  /**
   * `startDragging()` enters a native OS window-move loop (Windows:
   * `DragWindow`'s own modal message loop off `WM_SYSCOMMAND`/`SC_MOVE`) on
   * the SAME UI thread that pumps the widget window's other input and IPC
   * traffic. Item 20-7: calling it unconditionally on every mousedown -
   * including the SECOND click of a double-click - lets that native loop's
   * own message pump race the DOM's own double-click detection for the
   * mouseup that follows; on a real (non-zero-latency) machine the loop can
   * still be draining messages when the second click's mouseup arrives,
   * consuming it before Chromium's input pipeline ever sees it, so `detail`
   * never reaches 2 and `dblclick` (`toggleFullWidth` below) never fires.
   * `event.detail` (native click-count, tracked by the browser process
   * itself off the OS's own double-click time/distance thresholds) is 2+ for
   * a click that is already part of a multi-click sequence - never asking
   * the OS to start a window move for one of those leaves the double-click
   * gesture entirely alone to complete undisturbed, at the cost of a
   * (harmless) inability to drag-move by holding down the second click of a
   * double-click, which nothing relies on.
   */
  const startDrag = (event: MouseEvent) => {
    if (primaryButton(event) && event.detail <= 1) void getCurrentWindow().startDragging();
  };
  const startResize = (direction: ResizeDirection) => (event: MouseEvent) => {
    if (!primaryButton(event)) return;
    event.stopPropagation();
    void getCurrentWindow().startResizeDragging(direction);
  };

  const restore = async () => {
    // Prefers the in-memory ref (same-session fast path); falls back to a
    // fresh storage read for the post-restart case, where the ref was seeded
    // at mount but `localStorage` remains the authoritative source.
    const previous = previousGeometryRef.current ?? readStoredNormalGeometry(id);
    if (!previous) {
      console.warn("au-widget-frame: no stored geometry to restore, leaving the window as-is");
      return;
    }
    const window = getCurrentWindow();
    await window.setPosition(previous.position);
    await window.setSize(previous.size);
    previousGeometryRef.current = null;
    clearStoredNormalGeometry(id);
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
    const previous = { position, size };
    previousGeometryRef.current = previous;
    // Written before the window actually moves, so a crash or restart mid-
    // expand still has a "normal" geometry to fall back to.
    writeStoredNormalGeometry(id, previous);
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
