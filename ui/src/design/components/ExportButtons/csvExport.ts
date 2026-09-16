export type ExportCell = string | number | boolean | null;

/**
 * A leading `=`, `+`, `-`, or `@` lets a CSV cell execute as a spreadsheet
 * formula when the file is opened in Excel/Sheets/LibreOffice ("CSV/formula
 * injection") - dangerous for any cell built from user-controlled data, e.g.
 * a target name or host. Neither of the two implementations this module
 * replaces guarded against this; the guard here prefixes a single quote,
 * which spreadsheet apps display literally instead of evaluating. Only
 * string cells are checked - guarding numbers/booleans too would misfire on
 * a legitimate negative number (its string form also starts with `-`).
 */
const FORMULA_INJECTION_PREFIX = /^[=+\-@]/;

function guardFormulaInjection(text: string): string {
  return FORMULA_INJECTION_PREFIX.test(text) ? `'${text}` : text;
}

function escapeCell(value: ExportCell): string {
  if (value === null) return "";
  const text = typeof value === "string" ? guardFormulaInjection(value) : String(value);
  return /["\r\n,]/.test(text) ? `"${text.replace(/"/g, '""')}"` : text;
}

/**
 * Shared CSV/JSON export table - the one dialect used by every feature's
 * client-side export (installs' inventory/timeline, reachability's
 * targets/incidents/history), mirroring `uplink_core::export::ExportTable`'s
 * dialect: CRLF rows, cells quoted only when needed, an empty CSV cell /
 * `null` JSON value for an unknown value - never `0` or `""`.
 *
 * Collapses the two client-side CSV utilities that existed after item 5-2
 * (`features/installs/lib/csv.ts` and `features/reachability/lib/export.ts`)
 * into one module paired with the design system's `ExportButtons`, so every
 * feature builds a table and calls `.download()` instead of reimplementing
 * escaping.
 */
export class ExportTable {
  constructor(
    readonly headers: string[],
    readonly rows: ExportCell[][],
  ) {}

  static fromRows<T>(headers: string[], items: T[], toRow: (item: T) => ExportCell[]): ExportTable {
    return new ExportTable(headers, items.map(toRow));
  }

  /** RFC 4180-ish: CRLF between rows, no trailing newline. */
  toCsv(): string {
    return [this.headers, ...this.rows].map((row) => row.map(escapeCell).join(",")).join("\r\n");
  }

  /**
   * One object per row, keys in header order, `null` for unknown. Values are
   * emitted as-is (no formula guard) - JSON isn't opened by spreadsheet
   * software, so guarding it would just corrupt otherwise-valid data (e.g. a
   * host literally named `-example.com`).
   */
  toJson(): string {
    const objects = this.rows.map((row) =>
      Object.fromEntries(this.headers.map((header, index) => [header, row[index] ?? null])),
    );
    return JSON.stringify(objects, null, 2);
  }

  /** Parses CSV produced by `toCsv` back into rows of strings (round-trip tests). */
  static parseCsv(csv: string): string[][] {
    const rows: string[][] = [];
    let row: string[] = [];
    let field = "";
    let inQuotes = false;

    for (let i = 0; i < csv.length; i += 1) {
      const char = csv[i];
      if (inQuotes) {
        if (char === '"') {
          if (csv[i + 1] === '"') {
            field += '"';
            i += 1;
          } else {
            inQuotes = false;
          }
        } else {
          field += char;
        }
        continue;
      }
      if (char === '"') {
        inQuotes = true;
      } else if (char === ",") {
        row.push(field);
        field = "";
      } else if (char === "\r") {
        // skip - the paired \n below closes the row
      } else if (char === "\n") {
        row.push(field);
        rows.push(row);
        row = [];
        field = "";
      } else {
        field += char;
      }
    }
    if (field.length > 0 || row.length > 0) {
      row.push(field);
      rows.push(row);
    }
    return rows;
  }

  download(baseName: string, format: "csv" | "json"): void {
    const csv = format === "csv";
    triggerDownload(
      `${baseName}.${format}`,
      csv ? this.toCsv() : this.toJson(),
      csv ? "text/csv" : "application/json",
    );
  }
}

/** Triggers a browser download - the only DOM-touching part of export. */
export function triggerDownload(filename: string, content: string, mimeType: string): void {
  const url = URL.createObjectURL(new Blob([content], { type: mimeType }));
  try {
    const anchor = document.createElement("a");
    anchor.href = url;
    anchor.download = filename;
    anchor.click();
  } finally {
    URL.revokeObjectURL(url);
  }
}
