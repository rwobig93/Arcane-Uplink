/**
 * Widget resource budget (item 6-13 decision), separate from the main UI's
 * 400 MB budget because widgets are optional and off by default. Measured
 * against in 6-17: a widget's own memory, i.e. its private bytes delta
 * (N=1 minus N=0 across the host and every WebView2 process it adds), not
 * shared working-set growth - see docs/performance/budget-verification.md's
 * "Widget budget" section. There is no cap on the number of widgets.
 */
export class WidgetBudget {
  public static readonly MEMORY_MB_PER_WIDGET = 80;
  public static readonly CPU_PCT_OF_ONE_CORE_PER_WIDGET = 1;
  public static readonly UPDATE_INTERVAL_MS = 1000;

  public static estimate(openWidgets: number): { memoryMb: number; cpuPct: number } {
    const count = Math.max(0, Math.floor(openWidgets));
    return {
      memoryMb: count * WidgetBudget.MEMORY_MB_PER_WIDGET,
      cpuPct: count * WidgetBudget.CPU_PCT_OF_ONE_CORE_PER_WIDGET,
    };
  }
}
