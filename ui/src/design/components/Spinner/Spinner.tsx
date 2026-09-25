import { usePrefersReducedMotion } from "../../hooks/usePrefersReducedMotion";
import "./spinner.css";

export type SpinnerSize = "sm" | "md" | "lg";

export interface SpinnerProps {
  /** Ring diameter. Defaults to `"md"`. */
  size?: SpinnerSize;
  className?: string;
  /** Screen-reader announcement (default `"Loading"`). */
  label?: string;
}

/**
 * Indeterminate rotating-ring primitive for "an action is in flight" states
 * (inline, small, often beside a button) - distinct from `Skeleton`, which
 * communicates "this content's shape is about to appear" (block-level,
 * layout-preserving). Drops the continuous rotation for a static ring under
 * `prefers-reduced-motion`, mirroring `Disclosure`'s precedent of branching
 * on `usePrefersReducedMotion()` in addition to the global CSS override.
 *
 * The ring is purely decorative (`aria-hidden`); a single visually-hidden
 * "Loading" text node inside a `role="status"` wrapper gives screen readers
 * one announcement instead of reading the raw markup.
 */
export function Spinner({ size = "md", className, label = "Loading" }: SpinnerProps) {
  const prefersReducedMotion = usePrefersReducedMotion();
  const ringClassName = ["au-spinner__ring", !prefersReducedMotion && "au-spinner__ring--spin"]
    .filter(Boolean)
    .join(" ");

  return (
    <span
      className={["au-spinner", `au-spinner--${size}`, className].filter(Boolean).join(" ")}
      role="status"
    >
      <span className={ringClassName} aria-hidden="true" />
      <span className="au-spinner__sr-only">{label}</span>
    </span>
  );
}
