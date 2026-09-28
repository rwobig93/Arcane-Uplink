import type { generated } from "../../../app/ipc/pillars";
import type { ComboboxOption } from "../../../design";

type TargetStatus = generated.reachability.TargetStatus;

/**
 * `TargetStatus[]` (from reachability's `Targets` read) -> `Combobox`
 * options, sorted by display label. Label is the target's configured name
 * (unique per target, unlike `host` which two targets could share); value is
 * its stable `id`, which is what `RuleKind::Reachability.target_id` actually
 * stores (20-15).
 */
export function targetStatusesToOptions(targets: readonly TargetStatus[]): ComboboxOption[] {
  return targets
    .map((status) => ({
      value: status.target.id,
      label: status.target.name,
      description: status.target.host,
    }))
    .sort((a, b) => a.label.localeCompare(b.label));
}
