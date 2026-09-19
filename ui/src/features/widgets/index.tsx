import { AddWidgetSection } from "./components/AddWidgetSection";
import { BudgetSection } from "./components/BudgetSection";
import { KeepOpenSection } from "./components/KeepOpenSection";
import { WidgetListSection } from "./components/WidgetListSection";
import { useWidgetActions } from "./hooks/useWidgetActions";
import { useWidgetsOverview } from "./hooks/useWidgetsOverview";
import { WidgetsClient } from "./lib/widgetsClient";
import { widgetTypes } from "./registry";
import "./widgets.css";

/**
 * `/widgets` (item 6-13): add, configure, open/close and remove desktop
 * widgets. Windows, config and layering live in Rust
 * (`ui/src-tauri/src/widgets/`); this page only calls its commands.
 */
export default function WidgetsPage() {
  const overview = useWidgetsOverview();
  const { busy, error, run } = useWidgetActions();
  const data = overview.data;
  const modes = data?.modes ?? [];
  const widgets = data?.widgets ?? [];

  return (
    <section className="au-widgets">
      <h1>Widgets</h1>
      {overview.isError && (
        <p className="au-widgets__error" role="alert">
          {`Could not load widgets: ${WidgetsClient.errorMessage(overview.error)}`}
        </p>
      )}
      {error && (
        <p className="au-widgets__error" role="alert">
          {error}
        </p>
      )}
      <AddWidgetSection
        types={widgetTypes.list()}
        modes={modes}
        busy={busy || !data}
        onAdd={(request) => run(() => WidgetsClient.add(request))}
      />
      <WidgetListSection
        widgets={widgets}
        modes={modes}
        registry={widgetTypes}
        busy={busy}
        onSetOpen={(id, open) => run(() => WidgetsClient.setOpen(id, open))}
        onSetMode={(id, mode) => run(() => WidgetsClient.setMode(id, mode))}
        onSetSettings={(id, settings) => run(() => WidgetsClient.setSettings(id, settings))}
        onRemove={(id) => run(() => WidgetsClient.remove(id))}
      />
      <KeepOpenSection
        enabled={data ? data.keepOpenWhenMainClosed : null}
        hidden={data?.hidden ?? false}
        onChange={(enabled) => run(() => WidgetsClient.setKeepOpen(enabled))}
      />
      <BudgetSection openWidgets={widgets.filter((w) => w.open).length} />
    </section>
  );
}
