import { useState } from "react";

import type { generated } from "../../../app/ipc/pillars";
import { TileSeeds } from "../lib/tileSeed";
import type { WidgetSeedSeries } from "../lib/types";

type ResourceSnapshot = generated.resources.ResourceSnapshot;

interface BuiltSeeds {
  series: WidgetSeedSeries[] | null;
  tileIds: readonly string[];
  seeds: TileSeeds;
}

const NONE: BuiltSeeds = { series: null, tileIds: [], seeds: TileSeeds.EMPTY };

function sameIds(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && a.every((id, index) => id === b[index]);
}

/**
 * The broadcast seed mapped onto this widget's tiles, built once - not on every feed tick. The
 * mapping needs the snapshot's totals (memory size, drive size, VRAM size) and the sensor the
 * CPU temperature tile picked, so it waits for the first snapshot; it is redone only when the
 * host sends a new seed or the widget's tile list changes.
 */
export function useTileSeeds(
  series: WidgetSeedSeries[] | null,
  snapshot: ResourceSnapshot | null,
  tileIds: readonly string[],
): TileSeeds {
  const [built, setBuilt] = useState<BuiltSeeds>(NONE);

  if (
    series !== null &&
    snapshot !== null &&
    (built.series !== series || !sameIds(built.tileIds, tileIds))
  ) {
    setBuilt({ series, tileIds: [...tileIds], seeds: TileSeeds.build(series, snapshot, tileIds) });
  }

  return built.seeds;
}
