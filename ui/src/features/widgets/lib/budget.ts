/**
 * Widget resource budget (item 6-13 decision), separate from the main UI's
 * 400 MB budget because widgets are optional and off by default. Measured
 * against in 6-17. There is no cap on the number of widgets.
 */
export class WidgetBudget {
  public static readonly RSS_MB_PER_WIDGET = 80;
  public static readonly CPU_PCT_OF_ONE_CORE_PER_WIDGET = 1;
  public static readonly UPDATE_INTERVAL_MS = 1000;

  public static estimate(openWidgets: number): { rssMb: number; cpuPct: number } {
    const count = Math.max(0, Math.floor(openWidgets));
    return {
      rssMb: count * WidgetBudget.RSS_MB_PER_WIDGET,
      cpuPct: count * WidgetBudget.CPU_PCT_OF_ONE_CORE_PER_WIDGET,
    };
  }
}
