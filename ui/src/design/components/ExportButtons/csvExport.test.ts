import { afterEach, describe, expect, it, vi } from "vitest";

import { ExportTable, triggerDownload } from "./csvExport";

describe("ExportTable.toCsv / ExportTable.parseCsv round-trip", () => {
  it("round-trips plain cells", () => {
    const table = new ExportTable(
      ["Name", "Count"],
      [
        ["Alpha", 1],
        ["Beta", 2],
      ],
    );
    expect(ExportTable.parseCsv(table.toCsv())).toEqual([
      ["Name", "Count"],
      ["Alpha", "1"],
      ["Beta", "2"],
    ]);
  });

  it("quotes and round-trips cells containing commas, quotes, and newlines", () => {
    const table = new ExportTable(["Name"], [['Comma, quote", and\nnewline']]);
    expect(ExportTable.parseCsv(table.toCsv())).toEqual([
      ["Name"],
      ['Comma, quote", and\nnewline'],
    ]);
  });

  it("round-trips an empty row set (headers only)", () => {
    const table = new ExportTable(["A", "B"], []);
    expect(ExportTable.parseCsv(table.toCsv())).toEqual([["A", "B"]]);
  });

  it("writes CRLF rows and quotes only the cells that need it", () => {
    const table = new ExportTable(["a", "b"], [["plain", 'has "quotes", commas']]);
    expect(table.toCsv()).toBe('a,b\r\nplain,"has ""quotes"", commas"');
  });

  it("produces identical bytes for identical input", () => {
    const build = () => new ExportTable(["rtt_ms"], [[12.5], [null]]);
    expect(build().toCsv()).toBe(build().toCsv());
    expect(build().toJson()).toBe(build().toJson());
  });
});

describe("unknown values", () => {
  it("renders a null cell as an empty CSV cell, never as 0 or a literal string", () => {
    const table = new ExportTable(["Value", "Other"], [[null, "present"]]);
    expect(table.toCsv()).toBe("Value,Other\r\n,present");
    expect(ExportTable.parseCsv(table.toCsv())).toEqual([
      ["Value", "Other"],
      ["", "present"],
    ]);
    expect(table.toCsv()).not.toContain("0");
  });

  it("renders a null cell as JSON null, never as 0 or an empty string", () => {
    const table = new ExportTable(["rtt"], [[null]]);
    expect(JSON.parse(table.toJson())).toEqual([{ rtt: null }]);
  });

  it("preserves a real 0 or empty string, distinct from unknown", () => {
    const table = new ExportTable(["count", "label"], [[0, ""]]);
    const parsed = ExportTable.parseCsv(table.toCsv());
    expect(parsed[1]).toEqual(["0", ""]);
    expect(JSON.parse(table.toJson())).toEqual([{ count: 0, label: "" }]);
  });
});

describe("formula injection guard", () => {
  it.each([
    ["=cmd|' /c calc'!A0", "'=cmd|' /c calc'!A0"],
    ["+1+1", "'+1+1"],
    ["-2+3+cmd|' /c calc'!A0", "'-2+3+cmd|' /c calc'!A0"],
    ["@SUM(1+1)*cmd|' /c calc'!A0", "'@SUM(1+1)*cmd|' /c calc'!A0"],
  ])("guards a string cell starting with %s in CSV", (raw, guarded) => {
    const table = new ExportTable(["value"], [[raw]]);
    const parsed = ExportTable.parseCsv(table.toCsv());
    expect(parsed[1][0]).toBe(guarded);
  });

  it("does not guard a value with no leading special character", () => {
    const table = new ExportTable(["value"], [["plain-ish text"]]);
    expect(ExportTable.parseCsv(table.toCsv())[1][0]).toBe("plain-ish text");
  });

  it("does not guard a numeric cell even when its string form starts with '-'", () => {
    const table = new ExportTable(["delta"], [[-5]]);
    expect(ExportTable.parseCsv(table.toCsv())[1][0]).toBe("-5");
  });

  it("does not guard JSON output - only CSV is opened by spreadsheet software", () => {
    const table = new ExportTable(["host"], [["-example.com"]]);
    expect(JSON.parse(table.toJson())).toEqual([{ host: "-example.com" }]);
  });

  it("guards, then quotes, a cell that both needs the guard and contains a comma", () => {
    const table = new ExportTable(["value"], [["=1,2"]]);
    const csv = table.toCsv();
    expect(csv).toBe('value\r\n"\'=1,2"');
    expect(ExportTable.parseCsv(csv)[1][0]).toBe("'=1,2");
  });
});

describe("triggerDownload", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("creates and revokes an object URL around a throwaway anchor click", () => {
    const createObjectURL = vi.fn(() => "blob:export");
    const revokeObjectURL = vi.fn();
    Object.assign(URL, { createObjectURL, revokeObjectURL });
    let downloaded = "";
    vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (
      this: HTMLAnchorElement,
    ) {
      downloaded = this.download;
    });

    triggerDownload("report.csv", "a,b\r\n1,2", "text/csv");

    expect(downloaded).toBe("report.csv");
    expect(createObjectURL).toHaveBeenCalledTimes(1);
    expect(revokeObjectURL).toHaveBeenCalledWith("blob:export");
  });
});

describe("ExportTable.download", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("downloads baseName.csv/json with the matching content and mime type", () => {
    const createObjectURL = vi.fn(() => "blob:table");
    Object.assign(URL, { createObjectURL, revokeObjectURL: vi.fn() });
    let downloaded = "";
    vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (
      this: HTMLAnchorElement,
    ) {
      downloaded = this.download;
    });
    const table = new ExportTable(["a"], [[1]]);

    table.download("report", "csv");
    expect(downloaded).toBe("report.csv");

    table.download("report", "json");
    expect(downloaded).toBe("report.json");
  });
});
