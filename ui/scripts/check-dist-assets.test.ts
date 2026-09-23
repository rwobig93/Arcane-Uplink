import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { chunkBaseName } from "./check-dist-assets.mjs";

const __dirname = dirname(fileURLToPath(import.meta.url));
const scriptPath = join(__dirname, "check-dist-assets.mjs");
const fixturesDir = join(__dirname, "__fixtures__", "check-dist-assets");

function runChecker(distDir: string) {
  return spawnSync(process.execPath, [scriptPath, distDir], { encoding: "utf8" });
}

describe("check-dist-assets.mjs", () => {
  it("exits 0 and reports a summary for a dist tree with no missing assets", () => {
    const result = runChecker(join(fixturesDir, "clean"));

    expect(result.status).toBe(0);
    expect(result.stdout).toMatch(
      /^check-dist-assets: ok - scanned \d+ file\(s\), checked \d+ reference\(s\)\.\s*$/,
    );
  });

  it("exits 1 and reports every missing asset for a dist tree with broken references", () => {
    const result = runChecker(join(fixturesDir, "broken"));

    expect(result.status).toBe(1);
    expect(result.stderr).toContain(
      "index.html: /assets/missing-entry-zzz99999.js -> assets/missing-entry-zzz99999.js (missing)",
    );
    expect(result.stderr).toContain(
      "assets/main-abc12345.js: /assets/missing-chunk-yyy88888.js -> assets/missing-chunk-yyy88888.js (missing)",
    );
    expect(result.stderr).toContain(
      "assets/main-abc12345.css: /assets/missing-font-xxx77777.woff2 -> assets/missing-font-xxx77777.woff2 (missing)",
    );
    expect(result.stderr).toContain("3 missing asset reference(s) found.");
  });

  it("exits 1 (never 0) when the dist directory does not exist", () => {
    const result = runChecker(join(fixturesDir, "does-not-exist"));

    expect(result.status).toBe(1);
    expect(result.stderr).toContain("dist directory not found or unreadable");
  });

  it("exits 1 (never 0) when the dist directory exists but is empty", () => {
    const emptyDir = mkdtempSync(join(tmpdir(), "check-dist-assets-empty-"));
    try {
      const result = runChecker(emptyDir);

      expect(result.status).toBe(1);
      expect(result.stderr).toContain("dist directory is empty");
    } finally {
      rmSync(emptyDir, { recursive: true, force: true });
    }
  });

  it("allowlists only the recognised computed new URL idiom, not every computed reference in the same chunk", () => {
    const result = runChecker(join(fixturesDir, "allowlist-narrow"));

    expect(result.status).toBe(1);
    expect(result.stderr).toContain(
      'assets/index-abc12345.js: computed new URL(someOtherVar, import.meta.url) is not allowlisted (chunk "index")',
    );
    expect(result.stderr).toContain("1 missing asset reference(s) found.");
    // The allowlisted shim idiom (`import.meta.resolve?import.meta.resolve(e):new URL(e,import.meta.url).href`)
    // in the same chunk and same file must not also be reported.
    expect(result.stderr).not.toContain("new URL(e, import.meta.url)");
  });
});

describe("chunkBaseName", () => {
  it("strips a standard Rollup/Vite hash suffix", () => {
    expect(chunkBaseName("main-abc12345.js")).toBe("main");
    expect(chunkBaseName("index-D64DVYdn.js")).toBe("index");
  });

  it("strips a hash suffix that itself contains a hyphen", () => {
    // Mirrors a real chunk name from ui/dist: Vite/Rollup hashes can contain
    // "-", so the hash character class must include it or this mis-parses.
    expect(chunkBaseName("connectionStatus-C2R2G-kW.js")).toBe("connectionStatus");
  });

  it("returns the filename unchanged when it does not match the hashed-chunk shape", () => {
    expect(chunkBaseName("not-a-chunk-name.txt")).toBe("not-a-chunk-name.txt");
  });
});
