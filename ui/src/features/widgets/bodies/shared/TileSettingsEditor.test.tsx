import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { ThemeProvider } from "../../../../design";
import type { generated } from "../../../../app/ipc/pillars";
import { diskBusyTileId, diskTileId, FULL_DEFAULT_TILE_IDS } from "../../lib/tiles";
import type { WidgetView } from "../../lib/types";
import { WidgetsClient } from "../../lib/widgetsClient";
import type { TilePreviewProps } from "../../registry/types";
import { TILE_MIN_WIDTH as FULL_TILE_MIN_WIDTH } from "../full";
import { GAUGE_PREVIEW_SIZE, GaugesTilePreview } from "../gauges/GaugesTilePreview";
import { FULL_STRIP_TILE_PREVIEW } from "./TilePreview";
import { TileSettingsEditor, type TileSettingsEditorProps } from "./TileSettingsEditor";

type ResourceSnapshot = generated.resources.ResourceSnapshot;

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

/** `TileSettingsEditor` (14-16) renders real `<Tile>`/`<Gauge>` previews, which need a
 * `ThemeProvider` ancestor - see `Tile.tsx`'s/`Gauge.tsx`'s `useTheme()` calls. Production always
 * has one (the app shell), so this only matters for tests. Defaults every 17-8 capability prop to
 * the tile-strip shape (`full`'s own) so existing tests read the same as before; individual tests
 * override what they're specifically exercising. */
function renderEditor(
  props: Partial<Omit<TileSettingsEditorProps, "widget" | "onChange">> &
    Pick<TileSettingsEditorProps, "widget" | "onChange">,
) {
  return render(
    <ThemeProvider>
      <TileSettingsEditor
        defaultTileIds={FULL_DEFAULT_TILE_IDS}
        includeDisks
        driveSnapshot={null}
        Preview={FULL_STRIP_TILE_PREVIEW}
        percentTilesOnly={false}
        chartScaleApplies
        previewSize={{ width: FULL_TILE_MIN_WIDTH, height: 36 }}
        {...props}
      />
    </ThemeProvider>,
  );
}

function driveSnapshotWith(diskName: string): ResourceSnapshot {
  return {
    ts_unix_ms: 1,
    cpu: { total_pct: 0, per_core_pct: [], frequency_mhz: null },
    memory: {
      total_bytes: 0,
      used_bytes: 0,
      available_bytes: 0,
      swap_total_bytes: 0,
      swap_used_bytes: 0,
    },
    disks: [
      {
        name: diskName,
        mount_point: `${diskName}\\`,
        total_bytes: 100,
        used_bytes: 10,
        read_bps: null,
        write_bps: null,
        smart: null,
        busy_pct: 5,
      },
    ],
    interfaces: [],
    gpus: [],
    top_processes: [],
    system: { uptime_secs: 0, load_average: null },
    pressure: null,
    temperatures: [],
    capabilities: {
      cpu_frequency_available: false,
      disk_io_available: false,
      gpu_available: false,
      per_process_gpu_available: false,
      pressure_available: false,
      load_average_available: false,
      temperatures_available: false,
      smart_available: false,
      cpu_temps_requires: null,
      cpu_temps_action_url: null,
    },
  };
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

  it("renders a real Tile preview for a selected tile from the static example data", () => {
    renderEditor({ widget: WIDGET, onChange: () => {} });
    const memoryRow = screen.getByRole("checkbox", { name: "Memory" }).closest("li")!;
    const preview = memoryRow.querySelector(".au-widget-tile-editor__preview .au-widget-tile");
    expect(preview).not.toBeNull();
    expect(preview?.textContent).toContain("Memory");
  });

  it("falls back to a placeholder that reads as hardware-absent, not a broken chart, when a selected tile's hardware isn't in the example data", () => {
    // `EXAMPLE_SNAPSHOT` reports no GPU (deliberately, so this branch stays exercised) - the
    // preview must not silently disappear along with it, and (19-6) must read as absent hardware
    // rather than an unlabelled empty box indistinguishable from a failed chart.
    renderEditor({ widget: WIDGET, onChange: () => {} });
    const gpuRow = screen.getByRole("checkbox", { name: "GPU" }).closest("li")!;
    expect(gpuRow.querySelector(".au-widget-tile-editor__preview .au-widget-tile")).toBeNull();
    expect(gpuRow.querySelector(".au-widget-tile-editor__preview-placeholder")?.textContent).toBe(
      "GPU (not detected)",
    );
  });

  // 17-13: an arbitrary drive name (not hardcoded in `EXAMPLE_SNAPSHOT`, which only names "C:")
  // must still render a real preview rather than the label-only placeholder.
  it("renders a real preview for a disk: tile whose drive name isn't the fixture's own", () => {
    const id = diskTileId("Data");
    const widget = { ...WIDGET, settings: { tiles: [id] } };
    renderEditor({ widget, onChange: () => {}, driveSnapshot: driveSnapshotWith("Data") });
    const row = screen.getByRole("checkbox", { name: /\(space\)/ }).closest("li")!;
    expect(row.querySelector(".au-widget-tile-editor__preview .au-widget-tile")).not.toBeNull();
    expect(row.querySelector(".au-widget-tile-editor__preview-placeholder")).toBeNull();
  });

  it("renders a real preview for a disk-busy: tile whose drive name isn't the fixture's own", () => {
    const id = diskBusyTileId("Data");
    const widget = { ...WIDGET, settings: { tiles: [id] } };
    renderEditor({ widget, onChange: () => {}, driveSnapshot: driveSnapshotWith("Data") });
    const row = screen.getByRole("checkbox", { name: /\(I\/O\)/ }).closest("li")!;
    expect(row.querySelector(".au-widget-tile-editor__preview .au-widget-tile")).not.toBeNull();
    expect(row.querySelector(".au-widget-tile-editor__preview-placeholder")).toBeNull();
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

  // 17-8 Defect 3.
  it("hides the chart-scale control when the type's capability says it doesn't apply", () => {
    renderEditor({ widget: WIDGET, onChange: () => {}, chartScaleApplies: false });
    expect(screen.queryByLabelText("Chart scale")).toBeNull();
  });

  it("does not drop or force the stored chartScale when the control isn't shown", () => {
    const onChange = vi.fn();
    const widget = { ...WIDGET, settings: { tiles: ["cpu-load"], chartScale: "dynamic" } };
    renderEditor({ widget, onChange, chartScaleApplies: false });
    fireEvent.click(screen.getByRole("checkbox", { name: "CPU" }));
    // Toggling a tile still round-trips the existing chartScale untouched - hiding the control
    // never silently resets or forces it to a different value.
    expect(onChange).toHaveBeenCalledWith({ tiles: [], chartScale: "dynamic" });
  });

  // 17-8 Defect 2.
  it("renders each selected tile through the type's own Preview affordance rather than a hardcoded Tile", () => {
    function StubPreview({ tile }: TilePreviewProps) {
      return <div data-testid="stub-preview">{tile.label}</div>;
    }
    const widget = { ...WIDGET, settings: { tiles: ["cpu-load"] } };
    renderEditor({ widget, onChange: () => {}, Preview: StubPreview });
    expect(screen.getByTestId("stub-preview")).toHaveTextContent("CPU");
  });

  it("gauges' real Preview renders a Gauge ring, not the tile-strip look - the preview matches the type's actual presentation", () => {
    const widget = { ...WIDGET, kind: "gauges", settings: { tiles: ["cpu-load"] } };
    renderEditor({ widget, onChange: () => {}, Preview: GaugesTilePreview });
    // The preview wrapper is `aria-hidden` (decorative, duplicating the checkbox label right next
    // to it), so this queries the DOM directly rather than via role - same convention the
    // pre-existing `Tile` preview assertions above use.
    const cpuRow = screen.getByRole("checkbox", { name: "CPU" }).closest("li")!;
    expect(cpuRow.querySelector(".au-widget-tile-editor__preview .au-gauge")).not.toBeNull();
    expect(cpuRow.querySelector(".au-widget-tile-editor__preview .au-widget-tile")).toBeNull();
  });

  // 19-6: jsdom computes no layout, so these assert the DECLARED numbers agree rather than
  // pretending to measure real overflow/clipping - a real render is what actually proves no
  // spillover (see this item's brief for the CDP procedure).
  it("sizes the preview box from the type's own previewSize capability, not a fixed box shared by every type", () => {
    const widget = { ...WIDGET, settings: { tiles: ["cpu-load"] } };
    renderEditor({ widget, onChange: () => {}, previewSize: { width: 123, height: 45 } });
    const box = screen
      .getByRole("checkbox", { name: "CPU" })
      .closest("li")!
      .querySelector<HTMLElement>(".au-widget-tile-editor__preview")!;
    expect(box.style.width).toBe("123px");
    expect(box.style.height).toBe("45px");
  });

  it("the full preview box is exactly as wide as full's own real tile min-width, so the box can actually contain what it renders", () => {
    const widget = { ...WIDGET, settings: { tiles: ["cpu-load"] } };
    renderEditor({
      widget,
      onChange: () => {},
      previewSize: { width: FULL_TILE_MIN_WIDTH, height: 36 },
    });
    const box = screen
      .getByRole("checkbox", { name: "CPU" })
      .closest("li")!
      .querySelector<HTMLElement>(".au-widget-tile-editor__preview")!;
    expect(box.querySelector(".au-widget-tile--full")).not.toBeNull();
    expect(box.style.width).toBe(`${FULL_TILE_MIN_WIDTH}px`);
  });

  it("the gauges preview box is exactly the size of the real Gauge ring it renders, so the ring can never spill past it", () => {
    const widget = { ...WIDGET, kind: "gauges", settings: { tiles: ["cpu-load"] } };
    renderEditor({
      widget,
      onChange: () => {},
      Preview: GaugesTilePreview,
      previewSize: { width: GAUGE_PREVIEW_SIZE, height: GAUGE_PREVIEW_SIZE },
    });
    const box = screen
      .getByRole("checkbox", { name: "CPU" })
      .closest("li")!
      .querySelector<HTMLElement>(".au-widget-tile-editor__preview")!;
    const ring = box.querySelector<HTMLElement>(".au-gauge")!;
    expect(ring).not.toBeNull();
    expect(box.style.width).toBe(ring.style.width);
    expect(box.style.height).toBe(ring.style.height);
  });

  // 17-7's picker invariant, enforced from the picker side (17-8).
  it("restricts the addable list to percent-shaped tiles when the type's capability requires it", () => {
    const widget = { ...WIDGET, kind: "gauges", settings: { tiles: ["cpu-load"] } };
    renderEditor({ widget, onChange: () => {}, percentTilesOnly: true });
    expect(screen.queryByRole("checkbox", { name: "CPU Temp" })).toBeNull();
    expect(screen.queryByRole("checkbox", { name: "Network In" })).toBeNull();
    expect(screen.getByRole("checkbox", { name: "Memory" })).toBeInTheDocument();
  });

  it("still offers every static tile when the type's capability does not restrict to percent-only", () => {
    const widget = { ...WIDGET, settings: { tiles: ["cpu-load"] } };
    renderEditor({ widget, onChange: () => {}, percentTilesOnly: false });
    expect(screen.getByRole("checkbox", { name: "CPU Temp" })).toBeInTheDocument();
  });

  // 17-8 Defect 1: drive discovery (the OPTION list) still needs real data, even though preview
  // values (asserted by the tests above) never do.
  it("still discovers a currently-plugged-in drive as a picker option from driveSnapshot", () => {
    const widget = { ...WIDGET, settings: { tiles: [] } };
    renderEditor({ widget, onChange: () => {}, driveSnapshot: driveSnapshotWith("D:") });
    expect(screen.getByRole("checkbox", { name: "D:\\ (I/O)" })).toBeInTheDocument();
    expect(screen.getByRole("checkbox", { name: "D:\\ (space)" })).toBeInTheDocument();
  });

  // The whole point of the change (17-8 Defect 1): rendering the editor - previews included -
  // makes no `widgets://feed` IPC calls at all. REVERT-CHECK: restoring a `useWidgetFeed()` call
  // inside `TileSettingsEditor` makes this test fail (confirmed manually per the completion
  // report) - kept as a plain assertion rather than a toggle so the fix can't regress silently.
  it("renders previews with no feed IPC at all", () => {
    const onFeedSpy = vi.spyOn(WidgetsClient, "onFeed");
    const replaySpy = vi.spyOn(WidgetsClient, "replayFeed");
    renderEditor({ widget: WIDGET, onChange: () => {} });
    expect(onFeedSpy).not.toHaveBeenCalled();
    expect(replaySpy).not.toHaveBeenCalled();
  });
});
