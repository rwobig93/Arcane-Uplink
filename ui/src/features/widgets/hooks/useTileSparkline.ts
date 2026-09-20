import { useState } from "react";
import type uPlot from "uplot";

/** One buffered reading: a metric value at the time it was reported. */
export interface SparklineSample {
  /** Unix ms, taken from the feed snapshot's own `ts_unix_ms` - never the wall clock. */
  ts: number;
  value: number;
}

/**
 * A tile sparkline's rolling time window, stored in the columnar
 * `[xSeconds, values]` shape `TimeSeries`/uPlot actually plot, so a feed tick
 * costs one array copy per tile instead of rebuilding a `Map` of `{ ts, value }`
 * objects, re-sorting it and then projecting it into two fresh arrays (item
 * 8-2: that churn was the single largest slice of a widget's main-thread time,
 * mostly as garbage collection).
 *
 * Immutable: `append` returns a new instance, or `this` when the sample adds
 * nothing (same or older timestamp - a duplicate broadcast, or React
 * re-invoking a render). Returning `this` is what lets `TimeSeries` skip
 * `uPlot.setData` entirely on a render where the data did not move, since it
 * keys its update effect on `data`'s identity.
 */
export class TileSparkline {
  public static readonly EMPTY = new TileSparkline([], []);

  /** uPlot-aligned `[xValues, yValues]`; x is seconds, matching the chart's non-time x scale. */
  public readonly data: uPlot.AlignedData;

  readonly #seconds: number[];
  readonly #values: number[];

  private constructor(seconds: number[], values: number[]) {
    this.#seconds = seconds;
    this.#values = values;
    this.data = [seconds, values];
  }

  /** A window holding just `sample`, or the empty window when there is nothing to plot yet. */
  public static of(sample: SparklineSample | null): TileSparkline {
    return sample === null
      ? TileSparkline.EMPTY
      : new TileSparkline([sample.ts / 1000], [sample.value]);
  }

  public get length(): number {
    return this.#seconds.length;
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

    const cutoff = seconds - windowMs / 1000;
    let dropped = 0;
    while (dropped < this.#seconds.length && this.#seconds[dropped] < cutoff) dropped++;

    const nextSeconds = this.#seconds.slice(dropped);
    const nextValues = this.#values.slice(dropped);
    nextSeconds.push(seconds);
    nextValues.push(sample.value);
    return new TileSparkline(nextSeconds, nextValues);
  }
}

/**
 * Rolling client-side sparkline window for one tile. `sample === null`
 * (unknown/degraded reading) is skipped rather than pushing a fabricated zero,
 * and leaves the window - and therefore the chart - untouched.
 *
 * Widget windows never open their own pillar subscription (data comes only from
 * the shared `widgets://feed` broadcast - see `WidgetHost`), so unlike the
 * overview HUD's `useSeededSparkline` there is no stored history to seed from:
 * the window fills live.
 */
export function useTileSparkline(sample: SparklineSample | null, windowMs: number): TileSparkline {
  const [lastSample, setLastSample] = useState(sample);
  const [sparkline, setSparkline] = useState(() => TileSparkline.of(sample));

  if (sample !== lastSample) {
    setLastSample(sample);
    if (sample !== null) setSparkline((current) => current.append(sample, windowMs));
  }

  return sparkline;
}
