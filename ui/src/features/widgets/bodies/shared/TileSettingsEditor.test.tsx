import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { ThemeProvider } from "../../../../design";
import type { WidgetView } from "../../lib/types";
import { FULL_DEFAULT_TILE_IDS } from "../../lib/tiles";
import { TileSettingsEditor, type TileSettingsEditorProps } from "./TileSettingsEditor";

const WIDGET: WidgetView = {
  id: "a",
  kind: "full",
  mode: "window",
  effectiveMode: "window",
  modeNote: null,
  open: true,
  geometry: { x: null, y: null, width: 720, height: 110 },
  settings: null,
};

/** `TileSettingsEditor` (14-16) renders real `<Tile>` previews, which need a `ThemeProvider`
 * ancestor for the sparkline's stroke colour - see `Tile.tsx`'s `useTheme()` call. Production
 * always has one (the app shell), so this only matters for tests. */
function renderEditor(props: Omit<TileSettingsEditorProps, "defaultTileIds" | "includeDisks">) {
  return render(
    <ThemeProvider>
      <TileSettingsEditor {...props} defaultTileIds={FULL_DEFAULT_TILE_IDS} includeDisks />
    </ThemeProvider>,
  );
}

describe("TileSettingsEditor", () => {
  it("lists the default tiles pre-checked, in order", () => {
    renderEditor({ widget: WIDGET, onChange: () => {} });
    const checked = screen
      .getAllByRole("checkbox", { checked: true })
      .map((el) => el.closest("li")?.textContent);
    expect(checked[0]).toContain("GPU VRAM");
    expect(checked).toHaveLength(FULL_DEFAULT_TILE_IDS.length);
  });

  it("adds a tile to the end of the order when its checkbox is checked", () => {
    const onChange = vi.fn();
    const widget = { ...WIDGET, settings: { tiles: ["cpu-load"] } };
    renderEditor({ widget, onChange });
    fireEvent.click(screen.getByRole("checkbox", { name: /Memory/ }));
    expect(onChange).toHaveBeenCalledWith({ tiles: ["cpu-load", "memory"] });
  });

  it("removes a tile when its checkbox is unchecked", () => {
    const onChange = vi.fn();
    const widget = { ...WIDGET, settings: { tiles: ["cpu-load", "memory"] } };
    renderEditor({ widget, onChange });
    fireEvent.click(screen.getByRole("checkbox", { name: "CPU" }));
    expect(onChange).toHaveBeenCalledWith({ tiles: ["memory"] });
  });

  it("reorders a selected tile with the move buttons, disabled at each end", () => {
    const onChange = vi.fn();
    const widget = { ...WIDGET, settings: { tiles: ["cpu-load", "memory", "gpu-load"] } };
    renderEditor({ widget, onChange });
    expect(screen.getByRole("button", { name: "Move CPU up" })).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "Move Memory down" }));
    expect(onChange).toHaveBeenCalledWith({ tiles: ["cpu-load", "gpu-load", "memory"] });
  });

  it("a middle tile's move buttons stay enabled - dragging never disables the keyboard path", () => {
    const widget = { ...WIDGET, settings: { tiles: ["cpu-load", "memory", "gpu-load"] } };
    renderEditor({ widget, onChange: () => {} });
    expect(screen.getByRole("button", { name: "Move Memory up" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "Move Memory down" })).toBeEnabled();
  });

  it("is collapsed by default", () => {
    renderEditor({ widget: WIDGET, onChange: () => {} });
    expect(screen.getByRole("button", { name: "Tiles" })).toHaveAttribute("aria-expanded", "false");
  });

  it("expands when the disclosure trigger is clicked", () => {
    renderEditor({ widget: WIDGET, onChange: () => {} });
    const trigger = screen.getByRole("button", { name: "Tiles" });
    fireEvent.click(trigger);
    expect(trigger).toHaveAttribute("aria-expanded", "true");
  });

  it("renders a real Tile preview for a selected tile with live data available", () => {
    renderEditor({ widget: WIDGET, onChange: () => {} });
    const memoryRow = screen.getByRole("checkbox", { name: "Memory" }).closest("li")!;
    const preview = memoryRow.querySelector(".au-widget-tile-editor__preview .au-widget-tile");
    expect(preview).not.toBeNull();
    expect(preview?.textContent).toContain("Memory");
  });

  it("falls back to a label placeholder when a selected tile's hardware isn't currently reported", () => {
    // The test feed has no GPU (`useWidgetFeed`'s empty snapshot), so `buildTiles` drops it -
    // the preview must not silently disappear along with it.
    renderEditor({ widget: WIDGET, onChange: () => {} });
    const gpuRow = screen.getByRole("checkbox", { name: "GPU" }).closest("li")!;
    expect(gpuRow.querySelector(".au-widget-tile-editor__preview .au-widget-tile")).toBeNull();
    expect(gpuRow.querySelector(".au-widget-tile-editor__preview-placeholder")?.textContent).toBe(
      "GPU",
    );
  });

  function makeDataTransfer() {
    return { setData: vi.fn(), getData: vi.fn(), effectAllowed: "", dropEffect: "" };
  }

  it("reorders selected tiles via drag-and-drop, writing the same change shape a button move would", () => {
    const onChange = vi.fn();
    const widget = { ...WIDGET, settings: { tiles: ["cpu-load", "memory", "gpu-load"] } };
    renderEditor({ widget, onChange });
    const cpuRow = screen.getByRole("checkbox", { name: "CPU" }).closest("li")!;
    const gpuRow = screen.getByRole("checkbox", { name: "GPU" }).closest("li")!;
    const dataTransfer = makeDataTransfer();
    fireEvent.dragStart(cpuRow, { dataTransfer });
    fireEvent.dragOver(gpuRow, { dataTransfer });
    fireEvent.drop(gpuRow, { dataTransfer });
    expect(onChange).toHaveBeenCalledWith({ tiles: ["memory", "gpu-load", "cpu-load"] });
  });

  it("exposes a chartScale control that round-trips the existing tiles", () => {
    const onChange = vi.fn();
    const widget = { ...WIDGET, settings: { tiles: ["cpu-load"], chartScale: "absolute" } };
    renderEditor({ widget, onChange });
    fireEvent.change(screen.getByLabelText("Chart scale"), { target: { value: "dynamic" } });
    expect(onChange).toHaveBeenCalledWith({ tiles: ["cpu-load"], chartScale: "dynamic" });
  });
});
