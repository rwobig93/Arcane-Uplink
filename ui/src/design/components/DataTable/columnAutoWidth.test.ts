import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import {
  AUTO_WIDTH_MAX,
  AUTO_WIDTH_MIN,
  AUTO_WIDTH_PADDING,
  computeAutoColumnSizes,
  computeColumnAutoWidth,
  computeColumnsSignature,
  computeDataSignature,
  createTextMeasurer,
  isCanvasTextMeasurementSupported,
  resolveAccessorFn,
  resolveColumnId,
  sampleColumnValues,
  stringifyColumnValue,
  type AutoWidthColumnDef,
} from "./columnAutoWidth";

/** Deterministic fake font metric - 7px per character, no font-shorthand parsing involved. */
const measureByCharCount = (text: string) => text.length * 7;

interface HostRow {
  host: string;
  status: string;
}

describe("computeColumnAutoWidth", () => {
  it("sizes from whichever of header/content is wider, plus padding", () => {
    const width = computeColumnAutoWidth(
      { header: "HOST", sampleValues: ["arcane-node-001", "arcane-node-002-longer"] },
      measureByCharCount,
      measureByCharCount,
    );
    // "arcane-node-002-longer" (22 chars) is the widest input -> 22*7 + padding.
    expect(width).toBe(22 * 7 + AUTO_WIDTH_PADDING);
  });

  it("clamps to the component-level minimum for very short content", () => {
    const width = computeColumnAutoWidth(
      { header: "ID", sampleValues: ["1", "2"] },
      measureByCharCount,
      measureByCharCount,
    );
    expect(width).toBe(AUTO_WIDTH_MIN);
  });

  it("clamps to the component-level maximum for a pathologically long value", () => {
    const width = computeColumnAutoWidth(
      { header: "Path", sampleValues: ["x".repeat(200)] },
      measureByCharCount,
      measureByCharCount,
    );
    expect(width).toBe(AUTO_WIDTH_MAX);
  });

  it("respects a column's own minSize/maxSize over the component defaults", () => {
    const width = computeColumnAutoWidth(
      { header: "ID", sampleValues: ["1"], minSize: 120, maxSize: 140 },
      measureByCharCount,
      measureByCharCount,
    );
    expect(width).toBe(120);
  });

  it("ignores empty sampled values (e.g. a whole-row accessor with no string form)", () => {
    const width = computeColumnAutoWidth(
      { header: "Actions", sampleValues: ["", "", ""] },
      measureByCharCount,
      measureByCharCount,
    );
    // Only the header ("Actions", 7 chars) contributes.
    expect(width).toBe(Math.max(7 * 7 + AUTO_WIDTH_PADDING, AUTO_WIDTH_MIN));
  });
});

describe("sampleColumnValues", () => {
  it("returns every row's value when data fits within the sample size", () => {
    const data: HostRow[] = [
      { host: "a", status: "up" },
      { host: "b", status: "down" },
    ];
    const values = sampleColumnValues(data, (row) => row.host, 10);
    expect(values).toEqual(["a", "b"]);
  });

  it("bounds the sample to sampleSize regardless of data length", () => {
    const data: HostRow[] = Array.from({ length: 5000 }, (_, i) => ({
      host: `host-${i}`,
      status: "up",
    }));
    const values = sampleColumnValues(data, (row) => row.host, 64);
    expect(values.length).toBe(64);
  });

  it("includes the first row and reaches toward the end of a large dataset", () => {
    const data: HostRow[] = Array.from({ length: 1000 }, (_, i) => ({
      host: `host-${i}`,
      status: "up",
    }));
    const values = sampleColumnValues(data, (row) => row.host, 64);
    expect(values[0]).toBe("host-0");
    const lastIndex = Number(values[values.length - 1].split("-")[1]);
    // The stride sample should get well past the first head-count rows.
    expect(lastIndex).toBeGreaterThan(500);
  });
});

describe("resolveColumnId", () => {
  it("prefers an explicit id", () => {
    const column: AutoWidthColumnDef<HostRow> = {
      id: "host-id",
      accessorKey: "host",
      header: "Host",
    };
    expect(resolveColumnId(column, 0)).toBe("host-id");
  });

  it("falls back to accessorKey when there is no id", () => {
    const column: AutoWidthColumnDef<HostRow> = { accessorKey: "host", header: "Host" };
    expect(resolveColumnId(column, 0)).toBe("host");
  });

  it("falls back to the header string when there is no id or accessorKey", () => {
    const column: AutoWidthColumnDef<HostRow> = { header: "Host" };
    expect(resolveColumnId(column, 0)).toBe("Host");
  });

  it("falls back to a position-based key for a JSX (non-string) header with no id/key", () => {
    const column: AutoWidthColumnDef<HostRow> = { header: () => "Host" };
    expect(resolveColumnId(column, 3)).toBe("__autoWidthColumn_3");
  });
});

describe("resolveAccessorFn", () => {
  it("returns the column's accessorFn directly when present", () => {
    const accessorFn = (row: HostRow) => row.host;
    const column: AutoWidthColumnDef<HostRow> = { accessorFn };
    expect(resolveAccessorFn(column)).toBe(accessorFn);
  });

  it("synthesises an accessor from accessorKey when there is no accessorFn", () => {
    const column: AutoWidthColumnDef<HostRow> = { accessorKey: "status" };
    const accessorFn = resolveAccessorFn(column);
    expect(accessorFn).not.toBeNull();
    expect(accessorFn?.({ host: "a", status: "online" }, 0)).toBe("online");
  });

  it("returns null for a display column with neither accessorFn nor accessorKey", () => {
    const column: AutoWidthColumnDef<HostRow> = { header: "Actions" };
    expect(resolveAccessorFn(column)).toBeNull();
  });
});

describe("stringifyColumnValue", () => {
  it.each([
    [null, ""],
    [undefined, ""],
    ["already a string", "already a string"],
    [42, "42"],
    [true, "true"],
    [12345678901234567890n, "12345678901234567890"],
  ])("stringifies %p as %p", (input, expected) => {
    expect(stringifyColumnValue(input)).toBe(expected);
  });

  it("formats a Date via toLocaleString", () => {
    const date = new Date(2024, 0, 1);
    expect(stringifyColumnValue(date)).toBe(date.toLocaleString());
  });

  it("measures a plain object (e.g. a whole-row accessor) as empty, not '[object Object]'", () => {
    expect(stringifyColumnValue({ id: 1, name: "row" })).toBe("");
  });
});

describe("computeAutoColumnSizes", () => {
  const data: HostRow[] = [
    { host: "arcane-node-001", status: "online" },
    { host: "arcane-node-002-a-much-longer-hostname", status: "offline" },
  ];
  const measurers = { header: measureByCharCount, cell: measureByCharCount };

  it("computes a size for a column with no explicit size", () => {
    const columns: AutoWidthColumnDef<HostRow>[] = [
      { id: "host", header: "Host", accessorFn: (row) => row.host },
    ];
    const sizes = computeAutoColumnSizes(columns, data, measurers);
    expect(sizes.host).toBeGreaterThan(AUTO_WIDTH_MIN);
  });

  it("never computes a size for a column that already sets an explicit size", () => {
    const columns: AutoWidthColumnDef<HostRow>[] = [
      { id: "host", header: "Host", accessorFn: (row) => row.host, size: 160 },
    ];
    const sizes = computeAutoColumnSizes(columns, data, measurers);
    expect(sizes.host).toBeUndefined();
  });

  it("gives a long-header column a wider computed size than a short-header column with equally short content", () => {
    const columns: AutoWidthColumnDef<HostRow>[] = [
      { id: "short", header: "ID", accessorFn: () => "1" },
      { id: "long", header: "A Very Long Column Header Label", accessorFn: () => "1" },
    ];
    const sizes = computeAutoColumnSizes(columns, data, measurers);
    expect(sizes.long).toBeGreaterThan(sizes.short);
  });
});

describe("computeColumnsSignature / computeDataSignature", () => {
  it("is identical for structurally-equal columns/data with a fresh array identity each time", () => {
    const buildColumns = (): AutoWidthColumnDef<HostRow>[] => [
      { id: "host", header: "Host", accessorFn: (row) => row.host },
    ];
    const buildData = (): HostRow[] => [{ host: "arcane-node-001", status: "online" }];

    expect(computeColumnsSignature(buildColumns())).toBe(computeColumnsSignature(buildColumns()));
    expect(computeDataSignature(buildData(), buildColumns())).toBe(
      computeDataSignature(buildData(), buildColumns()),
    );
  });

  it("changes when a column's header label changes", () => {
    const columnsA: AutoWidthColumnDef<HostRow>[] = [{ id: "host", header: "Host" }];
    const columnsB: AutoWidthColumnDef<HostRow>[] = [{ id: "host", header: "Hostname" }];
    expect(computeColumnsSignature(columnsA)).not.toBe(computeColumnsSignature(columnsB));
  });

  it("changes when data content changes", () => {
    const columns: AutoWidthColumnDef<HostRow>[] = [
      { id: "host", header: "Host", accessorFn: (row) => row.host },
    ];
    const dataA: HostRow[] = [{ host: "arcane-node-001", status: "online" }];
    const dataB: HostRow[] = [{ host: "arcane-node-999", status: "online" }];
    expect(computeDataSignature(dataA, columns)).not.toBe(computeDataSignature(dataB, columns));
  });

  it("does not change when data length and anchor rows are unchanged", () => {
    const columns: AutoWidthColumnDef<HostRow>[] = [
      { id: "host", header: "Host", accessorFn: (row) => row.host },
    ];
    const dataA: HostRow[] = [
      { host: "a", status: "online" },
      { host: "b", status: "online" },
      { host: "c", status: "online" },
    ];
    const dataB = dataA.map((row) => ({ ...row }));
    expect(computeDataSignature(dataA, columns)).toBe(computeDataSignature(dataB, columns));
  });
});

describe("createTextMeasurer without canvas support (this repo's jsdom test environment)", () => {
  it("reports canvas text measurement as unsupported under jsdom", () => {
    // Documents the fallback's precondition (Decision 1's caveat) - jsdom never defines this
    // global, so the fallback heuristic below is exercised on every test run, not just here.
    expect(isCanvasTextMeasurementSupported()).toBe(false);
  });

  it("produces a monotonically increasing width as text gets longer", () => {
    const measure = createTextMeasurer("13px Inter");
    expect(measure("aa")).toBeGreaterThan(measure("a"));
    expect(measure("aaaa")).toBeGreaterThan(measure("aa"));
  });

  it("scales with the font's pixel size", () => {
    const small = createTextMeasurer("11px Inter")("hostname");
    const large = createTextMeasurer("20px Inter")("hostname");
    expect(large).toBeGreaterThan(small);
  });
});

describe("createTextMeasurer with canvas support mocked", () => {
  interface FakeCanvasContext {
    font: string;
    measureText: ReturnType<typeof vi.fn>;
  }

  // `createTextMeasurer`'s underlying canvas context is a module-level singleton, cached
  // forever the first time it's successfully resolved (see `getSharedCanvasContext` in
  // `columnAutoWidth.ts`) - so this fake has to be ONE stable object reused across every test in
  // this block (reset in place, never reassigned), matching that real caching behaviour rather
  // than fighting it.
  const fakeCtx: FakeCanvasContext = {
    font: "",
    // One deterministic "px per character" metric per distinct font string, so the test can
    // tell which font was active when `measureText` was called.
    measureText: vi.fn((text: string) => ({
      width: text.length * (fakeCtx.font.includes("11px") ? 5 : 9),
    })),
  };
  let originalGetContext: typeof HTMLCanvasElement.prototype.getContext;
  let originalCanvasRenderingContext2D: unknown;

  beforeEach(() => {
    fakeCtx.font = "";
    fakeCtx.measureText.mockClear();
    originalGetContext = HTMLCanvasElement.prototype.getContext;
    originalCanvasRenderingContext2D = (window as unknown as Record<string, unknown>)
      .CanvasRenderingContext2D;
    (window as unknown as Record<string, unknown>).CanvasRenderingContext2D = function () {};
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    HTMLCanvasElement.prototype.getContext = vi.fn(() => fakeCtx) as any;
  });

  afterEach(() => {
    HTMLCanvasElement.prototype.getContext = originalGetContext;
    (window as unknown as Record<string, unknown>).CanvasRenderingContext2D =
      originalCanvasRenderingContext2D;
  });

  it("uses the canvas context's measureText, not the fallback heuristic", () => {
    expect(isCanvasTextMeasurementSupported()).toBe(true);
    const measure = createTextMeasurer("11px Inter");
    expect(measure("host")).toBe(4 * 5);
    expect(fakeCtx.measureText).toHaveBeenCalledWith("host");
  });

  it("re-applies its own font on every call so a second measurer for a different font can't cross-contaminate it", () => {
    const headerMeasure = createTextMeasurer("11px Inter");
    const cellMeasure = createTextMeasurer("20px Inter");

    // Interleave calls the way DataTable.tsx does (header measurer, then cell measurer, then
    // header again) to prove the shared underlying context doesn't leak the last-set font.
    expect(headerMeasure("host")).toBe(4 * 5);
    expect(cellMeasure("host")).toBe(4 * 9);
    expect(headerMeasure("host")).toBe(4 * 5);
  });
});
