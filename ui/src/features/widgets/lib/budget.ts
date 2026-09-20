/**
 * Widget resource budget (item 6-13 decision), separate from the main UI's
 * 400 MB budget because widgets are optional and off by default. Measured
 * against in 6-17: a widget's own memory, i.e. its private bytes delta,
 * not shared working-set growth - see
 * docs/performance/budget-verification.md's "Widget budget" section. There
 * is no cap on the number of widgets.
 *
 * Shared-feed vs marginal per-widget split (item 8-1, user decision
 * 2026-09-19): opening the first widget also starts a shared once-per-second
 * live-data feed (one process-tree-wide cost, not repeated per widget), on
 * top of each widget's own window/WebView2 cost. `MEMORY_MB_PER_WIDGET` and
 * `CPU_PCT_OF_ONE_CORE_PER_WIDGET` below are the **marginal** per-widget
 * budget - the steady cost of one more widget once the feed is already
 * running (`scripts/perf/Measure-WidgetPerf.ps1` measures this as
 * `(total(N) - total(prevN)) / (N - prevN)` against the previous measured,
 * already-nonzero N) - not the one-time feed startup, which is budgeted and
 * reported separately by that harness and is not charged to any single
 * widget here. `estimate()` below therefore intentionally does not add a
 * feed-startup term: it is a real, one-time cost, but not yet a fixed,
 * measured constant stable enough to hard-code per kind/mode (see the
 * harness's own "not computable" case when only one non-baseline count is
 * measured) - see BudgetSection's copy for how this is surfaced to the user
 * instead.
 */
export class WidgetBudget {
  public static readonly MEMORY_MB_PER_WIDGET = 80;
  public static readonly CPU_PCT_OF_ONE_CORE_PER_WIDGET = 1;
  public static readonly UPDATE_INTERVAL_MS = 1000;

  /** Marginal-only estimate: `count` widgets at the per-widget budget above, not including
   *  the one-time shared-feed startup cost (see the class doc comment). */
  public static estimate(openWidgets: number): { memoryMb: number; cpuPct: number } {
    const count = Math.max(0, Math.floor(openWidgets));
    return {
      memoryMb: count * WidgetBudget.MEMORY_MB_PER_WIDGET,
      cpuPct: count * WidgetBudget.CPU_PCT_OF_ONE_CORE_PER_WIDGET,
    };
  }
}
