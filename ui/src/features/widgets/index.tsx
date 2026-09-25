import { AddWidgetSection } from "./components/AddWidgetSection";
import { BudgetSection } from "./components/BudgetSection";
import { KeepOpenSection } from "./components/KeepOpenSection";
import { WidgetListSection } from "./components/WidgetListSection";
import { useWidgetActions } from "./hooks/useWidgetActions";
import { useWidgetFeed } from "./hooks/useWidgetFeed";
import { useWidgetsOverview } from "./hooks/useWidgetsOverview";
import { WidgetsClient } from "./lib/widgetsClient";
import { widgetTypes } from "./registry";
import "./widgets.css";

/**
 * `/widgets` (item 6-13): add, configure, open/close and remove desktop
 * widgets. Windows, config and layering live in Rust
 * (`ui/src-tauri/src/widgets/`); this page only calls its commands.
 *
 * The single `useWidgetFeed()` call here (17-8) is the only place this page subscribes to
 * `widgets://feed` - its snapshot is threaded down through `WidgetListSection` to every tile-based
 * widget's settings editor as `driveSnapshot`, purely so those editors' pickers can discover
 * currently-plugged-in drives. Previously every editor called `useWidgetFeed()` itself, so N
 * widgets meant N independent subscriptions (kept open even while collapsed); now there is
 * exactly one, regardless of widget count.
 */
export default function WidgetsPage() {
  const overview = useWidgetsOverview();
  const feed = useWidgetFeed();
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
        driveSnapshot={feed.snapshot}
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
