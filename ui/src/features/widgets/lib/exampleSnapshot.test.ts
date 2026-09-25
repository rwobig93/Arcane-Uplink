import { describe, expect, it } from "vitest";

import { EXAMPLE_SNAPSHOT, exampleSnapshotForTile } from "./exampleSnapshot";
import { buildTiles, diskBusyTileId, diskTileId, STATIC_TILE_IDS } from "./tiles";

describe("EXAMPLE_SNAPSHOT", () => {
  it("is deterministic - a fixed timestamp, and the same tile output on every call", () => {
    expect(EXAMPLE_SNAPSHOT.ts_unix_ms).toBe(0);
    expect(buildTiles(EXAMPLE_SNAPSHOT, [...STATIC_TILE_IDS])).toEqual(
      buildTiles(EXAMPLE_SNAPSHOT, [...STATIC_TILE_IDS]),
    );
  });

  it("reports no GPU, so a gpu-* tile falls back to the editor's placeholder rather than a fabricated reading", () => {
    expect(EXAMPLE_SNAPSHOT.gpus).toHaveLength(0);
    expect(buildTiles(EXAMPLE_SNAPSHOT, ["gpu-load"])).toEqual([]);
  });

  it("resolves every static tile id to a real, non-placeholder value except the GPU family", () => {
    const nonGpuIds = STATIC_TILE_IDS.filter((id) => !id.startsWith("gpu-"));
    const tiles = buildTiles(EXAMPLE_SNAPSHOT, nonGpuIds);
    expect(tiles).toHaveLength(nonGpuIds.length);
    for (const tile of tiles) {
      expect(tile.value).not.toBe("—");
    }
  });

  it("carries one drive, so disk-shaped tiles (used-space and I/O) both resolve too", () => {
    expect(EXAMPLE_SNAPSHOT.disks).toHaveLength(1);
    const [disk] = EXAMPLE_SNAPSHOT.disks;
    expect(
      buildTiles(EXAMPLE_SNAPSHOT, [`disk:${disk.name}`, `disk-busy:${disk.name}`]),
    ).toHaveLength(2);
  });
});

describe("exampleSnapshotForTile (17-13)", () => {
  // On Windows a disk's `name` is the volume label, not "C:" - real ids seen on the test machine
  // are `disk:` (empty label) and `disk:Data`. Neither name is hardcoded in the fixture, so this
  // proves resolution works for an arbitrary name rather than coincidentally matching `EXAMPLE_SNAPSHOT`'s own disk.
  it("resolves a disk: tile id for an arbitrary drive name to a real, non-placeholder value", () => {
    const id = diskTileId("Data");
    const [tile] = buildTiles(exampleSnapshotForTile(id), [id]);
    expect(tile).toBeDefined();
    expect(tile.value).not.toBe("—");
  });

  it("resolves a disk-busy: tile id for an arbitrary drive name to a real, non-placeholder value", () => {
    const id = diskBusyTileId("Data");
    const [tile] = buildTiles(exampleSnapshotForTile(id), [id]);
    expect(tile).toBeDefined();
    expect(tile.value).not.toBe("—");
  });

  // The empty-label case matters specifically because it is what a real unlabelled Windows drive
  // reports (14-10) - an empty string must resolve exactly like any other name, not be treated as
  // "no drive requested".
  it("resolves an empty-label disk: id (an unlabelled Windows drive) just as well as a named one", () => {
    const id = diskTileId("");
    const [tile] = buildTiles(exampleSnapshotForTile(id), [id]);
    expect(tile).toBeDefined();
    expect(tile.value).not.toBe("—");
  });

  // Pins the deliberate GPU placeholder branch (`gpus: []`) so a future fix for the drive case
  // doesn't accidentally "fix" this one too - see `EXAMPLE_SNAPSHOT`'s own doc comment.
  it("still reports no GPU for a gpu-* id, unaffected by drive resolution", () => {
    expect(exampleSnapshotForTile("gpu-load").gpus).toHaveLength(0);
    expect(buildTiles(exampleSnapshotForTile("gpu-load"), ["gpu-load"])).toEqual([]);
  });
});
