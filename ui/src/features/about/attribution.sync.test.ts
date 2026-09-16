import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";
import { describe, expect, it } from "vitest";

import { DBIP_ATTRIBUTION_TEXT, DBIP_ATTRIBUTION_URL } from "./attribution";

/**
 * Guards against `./attribution.ts`'s hand-copied constants drifting from
 * `uplink-enrich`'s `DBIP_ATTRIBUTION_TEXT`/`DBIP_ATTRIBUTION_HTML`
 * (item 2-7's public API, `crates/uplink-enrich/src/geoip.rs`) - the source
 * of truth for the CC BY 4.0 attribution the DB-IP Lite licence requires.
 *
 * This reads the real Rust source file rather than a checked-in fixture
 * copy: a fixture is only as good as remembering to update it alongside the
 * Rust constant, which is exactly the drift this test exists to catch. The
 * repo-relative path from `ui/` to `crates/` is stable (both are fixed
 * top-level workspace directories - see `.claude/memories/repo/project-map.md`)
 * and Node's `fs` has no trouble reading outside the `ui/` package root, so
 * reading it directly isn't awkward here despite crossing package boundaries.
 */
const RUST_SOURCE_PATH = join(
  dirname(fileURLToPath(import.meta.url)),
  "../../../../crates/uplink-enrich/src/geoip.rs",
);

function readRustSource(): string {
  return readFileSync(RUST_SOURCE_PATH, "utf8");
}

function extractRustConst(source: string, name: string): string {
  const match = source.match(new RegExp(`pub const ${name}: &str = "([^"]*)";`));
  if (!match) {
    throw new Error(
      `could not find "pub const ${name}: &str = ...;" in ${RUST_SOURCE_PATH} - ` +
        "has it been renamed or removed? Update ui/src/features/about/attribution.ts to match.",
    );
  }
  return match[1];
}

function extractRustHtmlHref(source: string): string {
  const match = source.match(/pub const DBIP_ATTRIBUTION_HTML: &str =\s*r#"<a href="([^"]*)"/);
  if (!match) {
    throw new Error(
      `could not find "pub const DBIP_ATTRIBUTION_HTML: &str = ...;" in ${RUST_SOURCE_PATH} - ` +
        "has it been renamed or removed? Update ui/src/features/about/attribution.ts to match.",
    );
  }
  return match[1];
}

describe("DB-IP attribution stays in sync with crates/uplink-enrich", () => {
  it("matches DBIP_ATTRIBUTION_TEXT verbatim", () => {
    const rustText = extractRustConst(readRustSource(), "DBIP_ATTRIBUTION_TEXT");
    expect(DBIP_ATTRIBUTION_TEXT).toBe(rustText);
  });

  it("links to the same URL as DBIP_ATTRIBUTION_HTML's href", () => {
    const rustHref = extractRustHtmlHref(readRustSource());
    expect(DBIP_ATTRIBUTION_URL).toBe(rustHref);
  });
});
