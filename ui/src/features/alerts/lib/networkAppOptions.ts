import type { generated } from "../../../app/ipc/pillars";
import type { ComboboxOption } from "../../../design";

type AppTraffic = generated.network.AppTraffic;

/**
 * `AppTraffic[]` (from network's `Live` read) -> `Combobox` options, sorted
 * by display label. Label is the app's `display_name`; `description` is its
 * `exe_path` when known (some services have none), shown as the combobox
 * option's secondary text; value is the stable `app_identity_id`, which is
 * what `RuleKind::NetworkActivity.app_identity_id` actually stores (20-15).
 */
export function appTrafficToOptions(apps: readonly AppTraffic[]): ComboboxOption[] {
  return apps
    .map((app) => ({
      value: app.app.app_identity_id,
      label: app.app.display_name,
      description: app.app.exe_path ?? undefined,
    }))
    .sort((a, b) => a.label.localeCompare(b.label));
}
