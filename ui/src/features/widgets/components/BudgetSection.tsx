import { Panel } from "../../../design";
import { WidgetBudget } from "../lib/budget";

export interface BudgetSectionProps {
  openWidgets: number;
}

/** Estimated total cost of the open widgets against the per-widget budget. */
export function BudgetSection({ openWidgets }: BudgetSectionProps) {
  const { memoryMb, cpuPct } = WidgetBudget.estimate(openWidgets);
  const noun = openWidgets === 1 ? "widget" : "widgets";
  return (
    <Panel title="Resource budget">
      <p>
        {`${openWidgets} open ${noun}: estimated up to ${memoryMb} MB memory and ${cpuPct}% of one CPU core`}
      </p>
      <p className="au-widgets__hint">
        {`Each additional widget is its own window, budgeted at ${WidgetBudget.MEMORY_MB_PER_WIDGET} MB and ` +
          `${WidgetBudget.CPU_PCT_OF_ONE_CORE_PER_WIDGET}% of one core at a ` +
          `${WidgetBudget.UPDATE_INTERVAL_MS / 1000}s update, separate from the main window`}
      </p>
      {openWidgets > 0 && (
        <p className="au-widgets__hint">
          {"Opening the first widget also starts a shared live-data feed - a one-time cost, " +
            "not repeated per widget and not included in the estimate above"}
        </p>
      )}
    </Panel>
  );
}
