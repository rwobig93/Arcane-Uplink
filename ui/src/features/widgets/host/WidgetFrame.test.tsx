import { fireEvent, render, screen } from "@testing-library/react";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { afterEach, describe, expect, it, vi } from "vitest";

import { WidgetFrame } from "./WidgetFrame";
import "../widgets.css";

/**
 * Item 8-4: the frame used to render an always-on title row (`.au-widget-frame__handle`) that ate
 * most of a small widget's height. It's now an absolutely-positioned, hidden-by-default overlay
 * so tiles get almost the entire window - see `widgets.css`.
 *
 * Item 9-8: the overlay's title text is gone entirely (the user already knows which widget it is);
 * `title` is now only the frame's accessible name. A double-click toggles a `full`-kind widget
 * between the monitor's work-area width and its previous geometry.
 */

const MONITOR_WORK_AREA = { position: { x: 1920, y: 0 }, size: { width: 1600, height: 1000 } };
const CURRENT_POSITION = { x: 2000, y: 100 };
const CURRENT_SIZE = { width: 320, height: 64 };

/** Records every `plugin:window|set_position` / `plugin:window|set_size` call, args included. */
function mockWidgetWindow() {
  const calls: Array<{ cmd: string; args: unknown }> = [];
  mockWindows("widget-abc");
  mockIPC((cmd, args) => {
    calls.push({ cmd, args });
    switch (cmd) {
      case "plugin:window|current_monitor":
        return {
          name: "secondary",
          scaleFactor: 1,
          position: { x: 1920, y: 0 },
          size: { width: 1600, height: 1000 },
          workArea: MONITOR_WORK_AREA,
        };
      case "plugin:window|outer_position":
        return CURRENT_POSITION;
      case "plugin:window|outer_size":
        return CURRENT_SIZE;
      default:
        return null;
    }
  });
  return calls;
}

function geometryCalls(calls: Array<{ cmd: string; args: unknown }>, cmd: string) {
  return calls.filter((call) => call.cmd === cmd);
}

/**
 * `mockIPC` hands the frontend's raw call args straight to the callback (no
 * real IPC boundary to serialize them), so `set_position`/`set_size` calls
 * carry an actual `Position`/`Size` wrapper instance rather than the
 * `{ Physical: {...} }` shape the real backend would see. Pulls out the
 * physical x/y or width/height either way.
 */
function physicalPosition(args: unknown): { x: number; y: number } {
  const value = (args as { value: { position: { x: number; y: number } } }).value;
  return { x: value.position.x, y: value.position.y };
}

function physicalSize(args: unknown): { width: number; height: number } {
  const value = (args as { value: { size: { width: number; height: number } } }).value;
  return { width: value.size.width, height: value.size.height };
}

afterEach(() => {
  clearMocks();
  localStorage.clear();
});

describe("WidgetFrame", () => {
  it("has no always-on title row and no title text - the overlay only carries the close button", () => {
    mockWidgetWindow();
    const { container } = render(
      <WidgetFrame id="abc" title="Full Strip" expandable={false}>
        content
      </WidgetFrame>,
    );

    expect(container.querySelector(".au-widget-frame__handle")).toBeNull();
    expect(container.querySelector(".au-widget-frame__title")).toBeNull();
    expect(screen.queryByText("Full Strip")).toBeNull();

    const overlay = container.querySelector(".au-widget-frame__overlay");
    expect(overlay).not.toBeNull();
    const style = getComputedStyle(overlay as Element);
    expect(style.position).toBe("absolute");
    expect(style.opacity).toBe("0");

    // The title is repurposed as the frame's accessible name rather than dropped outright.
    expect(screen.getByRole("group", { name: "Full Strip" })).toBeInTheDocument();
  });

  it("keeps the close button reachable without a mouse even though it's hover/focus-only", () => {
    mockWidgetWindow();
    render(
      <WidgetFrame id="abc" title="Full Strip" expandable={false}>
        content
      </WidgetFrame>,
    );

    const close = screen.getByRole("button", { name: "Close widget" });
    // Present in the tab order (no `display: none`/`hidden`) and independently
    // clickable even while its transparent overlay parent ignores pointer events.
    expect(getComputedStyle(close).pointerEvents).toBe("auto");
    close.focus();
    expect(close).toHaveFocus();
  });

  it("double-click on a full widget expands it to the current monitor's work-area width", async () => {
    const calls = mockWidgetWindow();
    const { container } = render(
      <WidgetFrame id="abc" title="Full Strip" expandable={true}>
        content
      </WidgetFrame>,
    );

    fireEvent.doubleClick(container.querySelector(".au-widget-frame") as Element);
    await vi.waitFor(() => expect(geometryCalls(calls, "plugin:window|set_size")).toHaveLength(1));

    const setPosition = geometryCalls(calls, "plugin:window|set_position")[0].args;
    const setSize = geometryCalls(calls, "plugin:window|set_size")[0].args;
    // x moves to the work area's left edge, y is untouched.
    expect(physicalPosition(setPosition)).toEqual({
      x: MONITOR_WORK_AREA.position.x,
      y: CURRENT_POSITION.y,
    });
    // width becomes the work area's width, height is untouched.
    expect(physicalSize(setSize)).toEqual({
      width: MONITOR_WORK_AREA.size.width,
      height: CURRENT_SIZE.height,
    });
  });

  it("a second double-click restores the exact pre-expand geometry", async () => {
    const calls = mockWidgetWindow();
    const { container } = render(
      <WidgetFrame id="abc" title="Full Strip" expandable={true}>
        content
      </WidgetFrame>,
    );
    const frame = container.querySelector(".au-widget-frame") as Element;

    fireEvent.doubleClick(frame);
    await vi.waitFor(() => expect(geometryCalls(calls, "plugin:window|set_size")).toHaveLength(1));

    fireEvent.doubleClick(frame);
    await vi.waitFor(() => expect(geometryCalls(calls, "plugin:window|set_size")).toHaveLength(2));

    const restorePosition = geometryCalls(calls, "plugin:window|set_position")[1].args;
    const restoreSize = geometryCalls(calls, "plugin:window|set_size")[1].args;
    expect(physicalPosition(restorePosition)).toEqual(CURRENT_POSITION);
    expect(physicalSize(restoreSize)).toEqual(CURRENT_SIZE);
  });

  it("double-click on a non-full widget kind does nothing", () => {
    const calls = mockWidgetWindow();
    const { container } = render(
      <WidgetFrame id="abc" title="Compact" expandable={false}>
        content
      </WidgetFrame>,
    );

    fireEvent.doubleClick(container.querySelector(".au-widget-frame") as Element);
    expect(geometryCalls(calls, "plugin:window|set_size")).toHaveLength(0);
    expect(geometryCalls(calls, "plugin:window|set_position")).toHaveLength(0);
    expect(geometryCalls(calls, "plugin:window|current_monitor")).toHaveLength(0);
  });

  it("double-click on the close button does not trigger the toggle", () => {
    const calls = mockWidgetWindow();
    render(
      <WidgetFrame id="abc" title="Full Strip" expandable={true}>
        content
      </WidgetFrame>,
    );

    fireEvent.doubleClick(screen.getByRole("button", { name: "Close widget" }));
    expect(geometryCalls(calls, "plugin:window|set_size")).toHaveLength(0);
    expect(geometryCalls(calls, "plugin:window|set_position")).toHaveLength(0);
    expect(geometryCalls(calls, "plugin:window|current_monitor")).toHaveLength(0);
  });

  it("persists the pre-expand geometry so a restart-simulated remount can still restore it", async () => {
    const calls = mockWidgetWindow();
    const { container, unmount } = render(
      <WidgetFrame id="abc" title="Full Strip" expandable={true}>
        content
      </WidgetFrame>,
    );
    const frame = container.querySelector(".au-widget-frame") as Element;

    fireEvent.doubleClick(frame);
    await vi.waitFor(() => expect(geometryCalls(calls, "plugin:window|set_size")).toHaveLength(1));

    // Simulates the app restarting while expanded: the component tree is torn
    // down and rebuilt from scratch (a fresh `useRef`/`useState`), but
    // `localStorage` (unlike the in-memory ref) survives the round trip.
    unmount();
    expect(localStorage.getItem("au-widget-expand:abc")).not.toBeNull();

    const { container: remounted } = render(
      <WidgetFrame id="abc" title="Full Strip" expandable={true}>
        content
      </WidgetFrame>,
    );
    // A double-click on the fresh mount is a restore (not a second expand),
    // because it starts already knowing it's expanded.
    fireEvent.doubleClick(remounted.querySelector(".au-widget-frame") as Element);
    await vi.waitFor(() => expect(geometryCalls(calls, "plugin:window|set_size")).toHaveLength(2));

    const restorePosition = geometryCalls(calls, "plugin:window|set_position")[1].args;
    const restoreSize = geometryCalls(calls, "plugin:window|set_size")[1].args;
    expect(physicalPosition(restorePosition)).toEqual(CURRENT_POSITION);
    expect(physicalSize(restoreSize)).toEqual(CURRENT_SIZE);
    // Restoring clears the persisted entry - a further restart no longer
    // reopens already-expanded.
    expect(localStorage.getItem("au-widget-expand:abc")).toBeNull();
  });

  it("a widget that was never expanded remounts with no stored geometry to restore", () => {
    mockWidgetWindow();
    render(
      <WidgetFrame id="abc" title="Full Strip" expandable={true}>
        content
      </WidgetFrame>,
    );
    expect(localStorage.getItem("au-widget-expand:abc")).toBeNull();
  });

  /**
   * Item 20-7: `getCurrentWindow().startDragging()` enters a native OS
   * window-move loop on the same UI thread that also has to deliver the
   * mouseup completing a double-click - calling it unconditionally on every
   * mousedown (the confirmed cause) can consume that mouseup before the DOM
   * ever sees it, so a double-click's second click never reaches `detail`
   * 2 and `dblclick` never fires. `event.detail` (native click-count) is
   * how a mousedown identifies itself as part of a multi-click sequence
   * *before* `dblclick` itself has fired - the fix skips `startDragging()`
   * for any of those, not just the literal second one, so no click in an
   * in-progress multi-click gesture can trigger it.
   */
  it("does not start a native window drag for a mousedown that is part of a multi-click sequence", () => {
    const calls = mockWidgetWindow();
    const { container } = render(
      <WidgetFrame id="abc" title="Full Strip" expandable={true}>
        content
      </WidgetFrame>,
    );
    const frame = container.querySelector(".au-widget-frame") as Element;

    fireEvent.mouseDown(frame, { button: 0, detail: 1 });
    expect(geometryCalls(calls, "plugin:window|start_dragging")).toHaveLength(1);

    fireEvent.mouseDown(frame, { button: 0, detail: 2 });
    // Still just the one call from the first (genuinely single) click above -
    // the second click of the double-click never asked the OS to start a
    // window move, leaving the double-click gesture undisturbed.
    expect(geometryCalls(calls, "plugin:window|start_dragging")).toHaveLength(1);
  });
});
