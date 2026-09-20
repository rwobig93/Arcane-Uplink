import { useState } from "react";
import type uPlot from "uplot";

/** One buffered reading: a metric value at the time it was reported. */
export interface SparklineSample {
  /** Unix ms, taken from the feed snapshot's own `ts_unix_ms` - never the wall clock. */
  ts: number;
  value: number;
}

/**
 * Stored history for one tile, columnar (`ts[i]` belongs to `values[i]`, Unix ms), already on
 * the tile's display scale. Built by `TileSeeds` from the host's `widgets://feed` seed.
 */
export interface SparklineSeed {
  ts: number[];
  values: number[];
}

/** Broadcast cadence (`broadcast.rs` `SNAPSHOT_INTERVAL_MS`) and the stored sample spacing. */
const SAMPLE_INTERVAL_SECONDS = 1;
/**
 * A hole longer than this is a real hole - the agent was down, the widget was closed, or the
 * store has nothing for that stretch - and is plotted as a break in the line rather than a
 * segment joining two distant readings, which would read as a measured trend that never happened.
 */
const GAP_SECONDS = 3;

/**
 * A tile sparkline's fixed-length time window, stored in the columnar
 * `[xSeconds, values]` shape `TimeSeries`/uPlot actually plot, so a feed tick
 * costs one array copy per tile instead of rebuilding a `Map` of `{ ts, value }`
 * objects, re-sorting it and then projecting it into two fresh arrays (item
 * 8-2: that churn was the single largest slice of a widget's main-thread time,
 * mostly as garbage collection).
 *
 * The plotted window always spans `windowMs`, however few readings it holds (item 8-7): the
 * left edge is anchored by a `null`-valued point at `newest - windowMs`, and every hole inside
 * the window is marked by a `null` too. uPlot breaks its line at a `null`, so unknown stretches
 * are gaps - never a zero line, which would read as a real measurement of zero.
 *
 * Immutable: `append`/`merge` return a new instance, or `this` when the call adds
 * nothing (same or older timestamp - a duplicate broadcast, or React
 * re-invoking a render). Returning `this` is what lets `TimeSeries` skip
 * `uPlot.setData` entirely on a render where the data did not move, since it
 * keys its update effect on `data`'s identity.
 */
export class TileSparkline {
  public static readonly EMPTY = new TileSparkline([], [], 0);

  /** uPlot-aligned `[xValues, yValues]`; x is seconds, matching the chart's non-time x scale. */
  public readonly data: uPlot.AlignedData;

  readonly #seconds: number[];
  readonly #values: (number | null)[];
  readonly #samples: number;

  private constructor(seconds: number[], values: (number | null)[], samples: number) {
    this.#seconds = seconds;
    this.#values = values;
    this.#samples = samples;
    this.data = [seconds, values];
  }

  /** How many real readings are plotted; the window's anchor and gap markers do not count. */
  public get length(): number {
    return this.#samples;
  }

  /**
   * `sample` appended and anything older than `windowMs` before it dropped.
   * Eviction is relative to the newest sample's own timestamp rather than the
   * wall clock, so this stays a pure function of its arguments.
   */
  public append(sample: SparklineSample, windowMs: number): TileSparkline {
    const seconds = sample.ts / 1000;
    const newest = this.#seconds[this.#seconds.length - 1];
    if (newest !== undefined && seconds <= newest) return this;
    return TileSparkline._window(this.#seconds, this.#values, sample, windowMs);
  }

  /**
   * Stored history merged into the window. Readings already buffered win over a seed point with
   * the same timestamp (they are what the tile actually showed), so a seed that overlaps the
   * live data never duplicates or rewrites it.
   */
  public merge(seed: SparklineSeed, windowMs: number): TileSparkline {
    if (seed.ts.length === 0) return this;

    const seconds: number[] = [];
    const values: (number | null)[] = [];
    let seedIndex = 0;
    let index = 0;
    while (seedIndex < seed.ts.length || index < this.#seconds.length) {
      // Gap markers are not readings: dropping them here keeps one from
      // shadowing a seeded reading at the same timestamp. `_window` puts back
      // whichever markers the merged window still needs.
      if (index < this.#seconds.length && this.#values[index] === null) {
        index++;
        continue;
      }
      const seedSeconds = seedIndex < seed.ts.length ? seed.ts[seedIndex] / 1000 : Infinity;
      const bufferedSeconds = index < this.#seconds.length ? this.#seconds[index] : Infinity;
      if (bufferedSeconds <= seedSeconds) {
        if (bufferedSeconds === seedSeconds) seedIndex++;
        seconds.push(bufferedSeconds);
        values.push(this.#values[index]);
        index++;
      } else {
        seconds.push(seedSeconds);
        values.push(seed.values[seedIndex]);
        seedIndex++;
      }
    }
    return TileSparkline._window(seconds, values, null, windowMs);
  }

  /**
   * Rebuilds the plotted window from sorted readings: drops what fell out of it, re-derives the
   * left-edge anchor and the gap markers, and appends `extra` (the newest reading) when given.
   * Existing `null`s are skipped on the way in - they are markers, not data, and are recomputed
   * here so the result never depends on how the buffer was built.
   */
  private static _window(
    seconds: readonly number[],
    values: readonly (number | null)[],
    extra: SparklineSample | null,
    windowMs: number,
  ): TileSparkline {
    const buffered = seconds[seconds.length - 1];
    if (extra === null && buffered === undefined) return TileSparkline.EMPTY;
    const newest = extra !== null ? extra.ts / 1000 : buffered;

    const start = newest - windowMs / 1000;
    const outSeconds: number[] = [];
    const outValues: (number | null)[] = [];
    let previous: number | null = null;
    let samples = 0;

    const push = (x: number, value: number): void => {
      if (previous === null) {
        // Anchors the left edge so the chart spans the whole window even on its
        // first reading. `null`, never 0 - nothing was measured back there.
        if (x > start) {
          outSeconds.push(start);
          outValues.push(null);
        }
      } else if (x - previous > GAP_SECONDS) {
        outSeconds.push(previous + SAMPLE_INTERVAL_SECONDS);
        outValues.push(null);
      }
      outSeconds.push(x);
      outValues.push(value);
      previous = x;
      samples++;
    };

    for (let i = 0; i < seconds.length; i++) {
      const value = values[i];
      if (value === null || seconds[i] < start) continue;
      push(seconds[i], value);
    }
    if (extra !== null) push(extra.ts / 1000, extra.value);

    return new TileSparkline(outSeconds, outValues, samples);
  }
}

/**
 * Rolling sparkline window for one tile. `sample === null`
 * (unknown/degraded reading) is skipped rather than pushing a fabricated zero,
 * and leaves the window - and therefore the chart - untouched.
 *
 * Widget windows never open their own pillar subscription and never call the agent (data comes
 * only from the shared `widgets://feed` broadcast - see `WidgetHost`), so `seed` is not fetched
 * here the way the overview HUD's `useSeededSparkline` does it: the host fetches the history
 * once for every widget and broadcasts it, and `TileSeeds` maps it onto this tile. It is merged
 * once, on the render it first arrives.
 */
export function useTileSparkline(
  sample: SparklineSample | null,
  windowMs: number,
  seed: SparklineSeed | null = null,
): TileSparkline {
  const [lastSample, setLastSample] = useState(sample);
  const [lastSeed, setLastSeed] = useState(seed);
  const [sparkline, setSparkline] = useState(() => {
    const seeded = seed === null ? TileSparkline.EMPTY : TileSparkline.EMPTY.merge(seed, windowMs);
    return sample === null ? seeded : seeded.append(sample, windowMs);
  });

  if (seed !== lastSeed) {
    setLastSeed(seed);
    if (seed !== null) setSparkline((current) => current.merge(seed, windowMs));
  }
  if (sample !== lastSample) {
    setLastSample(sample);
    if (sample !== null) setSparkline((current) => current.append(sample, windowMs));
  }

  return sparkline;
}
