import { Tooltip } from "../../../design";

export interface FieldHelpProps {
  /** The field's own label text, e.g. "Cooldown (seconds)" - used only to
   * build this button's own accessible name, never shown visually. */
  label: string;
  /** What the field does, shown in the tooltip bubble and wired to this
   * button via `aria-describedby` while open. */
  description: string;
  className?: string;
}

/**
 * Hoverable/focusable "i" affordance for a rule editor field (17-6),
 * explaining what the field does. Built on the design system's `Tooltip`,
 * which is already portal-correct (14-1) and already keyboard-reachable:
 * it shows on focus as well as hover, and hides on blur or Escape - so this
 * needs no extra keyboard wiring of its own.
 *
 * A tooltip is a *description*, never an accessible *name* - `Tooltip` only
 * ever sets `aria-describedby` on its child. Since this trigger has no
 * visible text (just the "i" glyph), it carries its own `aria-label` so it
 * still has an accessible name independent of the tooltip's visibility.
 */
export function FieldHelp({ label, description, className }: FieldHelpProps) {
  return (
    <Tooltip label={description}>
      <button
        type="button"
        className={["au-alerts__field-help", className].filter(Boolean).join(" ")}
        aria-label={`${label} help`}
      >
        i
      </button>
    </Tooltip>
  );
}
