import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import type { WidgetView } from "../../lib/types";
import { FULL_DEFAULT_TILE_IDS } from "../../lib/tiles";
import { TileSettingsEditor } from "./TileSettingsEditor";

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

describe("TileSettingsEditor", () => {
  it("lists the default tiles pre-checked, in order", () => {
    render(
      <TileSettingsEditor
        widget={WIDGET}
        onChange={() => {}}
        defaultTileIds={FULL_DEFAULT_TILE_IDS}
        includeDisks
      />,
    );
    const checked = screen
      .getAllByRole("checkbox", { checked: true })
      .map((el) => el.closest("li")?.textContent);
    expect(checked[0]).toContain("GPU VRAM");
    expect(checked).toHaveLength(FULL_DEFAULT_TILE_IDS.length);
  });

  it("adds a tile to the end of the order when its checkbox is checked", () => {
    const onChange = vi.fn();
    const widget = { ...WIDGET, settings: { tiles: ["cpu-load"] } };
    render(
      <TileSettingsEditor
        widget={widget}
        onChange={onChange}
        defaultTileIds={FULL_DEFAULT_TILE_IDS}
        includeDisks
      />,
    );
    fireEvent.click(screen.getByRole("checkbox", { name: /Memory/ }));
    expect(onChange).toHaveBeenCalledWith({ tiles: ["cpu-load", "memory"] });
  });

  it("removes a tile when its checkbox is unchecked", () => {
    const onChange = vi.fn();
    const widget = { ...WIDGET, settings: { tiles: ["cpu-load", "memory"] } };
    render(
      <TileSettingsEditor
        widget={widget}
        onChange={onChange}
        defaultTileIds={FULL_DEFAULT_TILE_IDS}
        includeDisks
      />,
    );
    fireEvent.click(screen.getByRole("checkbox", { name: "CPU" }));
    expect(onChange).toHaveBeenCalledWith({ tiles: ["memory"] });
  });

  it("reorders a selected tile with the move buttons, disabled at each end", () => {
    const onChange = vi.fn();
    const widget = { ...WIDGET, settings: { tiles: ["cpu-load", "memory", "gpu-load"] } };
    render(
      <TileSettingsEditor
        widget={widget}
        onChange={onChange}
        defaultTileIds={FULL_DEFAULT_TILE_IDS}
        includeDisks
      />,
    );
    expect(screen.getByRole("button", { name: "Move CPU up" })).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "Move Memory down" }));
    expect(onChange).toHaveBeenCalledWith({ tiles: ["cpu-load", "gpu-load", "memory"] });
  });
});
