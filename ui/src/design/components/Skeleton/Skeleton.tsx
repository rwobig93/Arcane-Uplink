import { usePrefersReducedMotion } from "../../hooks/usePrefersReducedMotion";
import "./skeleton.css";

export type SkeletonVariant = "block" | "text" | "chart";

export interface SkeletonProps {
  /** Rendered shape: a rectangular block, a stack of text lines, or a
   * chart-area placeholder. Defaults to `"block"`. */
  variant?: SkeletonVariant;
  /** Explicit width for `"block"`/`"chart"` (CSS length or number of px). */
  width?: string | number;
  /** Explicit height for `"block"`/`"chart"` (CSS length or number of px). */
  height?: string | number;
  /** Number of lines for `variant="text"` (default 3). The last line is
   * rendered shorter so the stack doesn't look like a justified paragraph. */
  lines?: number;
  className?: string;
  /** Screen-reader announcement (default `"Loading"`). */
  label?: string;
}

/**
 * Layout-preserving loading placeholder: a shimmering block/line-stack/chart
 * shape that stands in for content whose size is already known. Disables the
 * shimmer sweep (falls back to a static fill) under `prefers-reduced-motion`,
 * per `Disclosure`'s precedent of branching on `usePrefersReducedMotion()`
 * rather than relying solely on the global CSS media-query override.
 *
 * Purely decorative shape(s) are `aria-hidden`; a single visually-hidden
 * "Loading" text node inside a `role="status"` wrapper gives screen readers
 * one announcement instead of reading the raw shimmer markup.
 */
export function Skeleton({
  variant = "block",
  width,
  height,
  lines = 3,
  className,
  label = "Loading",
}: SkeletonProps) {
  const prefersReducedMotion = usePrefersReducedMotion();
  const shapeClassName = ["au-skeleton__shape", !prefersReducedMotion && "au-skeleton__pulse"]
    .filter(Boolean)
    .join(" ");
  const rootClassName = ["au-skeleton", `au-skeleton--${variant}`, className]
    .filter(Boolean)
    .join(" ");

  if (variant === "text") {
    const lineCount = Math.max(1, lines);
    return (
      <div className={rootClassName} role="status">
        {Array.from({ length: lineCount }, (_, index) => (
          <div
            key={index}
            className={["au-skeleton__line", !prefersReducedMotion && "au-skeleton__pulse"]
              .filter(Boolean)
              .join(" ")}
            style={index === lineCount - 1 ? { width: "60%" } : undefined}
            aria-hidden="true"
          />
        ))}
        <span className="au-skeleton__sr-only">{label}</span>
      </div>
    );
  }

  return (
    <div className={rootClassName} role="status">
      <div className={shapeClassName} style={{ width, height }} aria-hidden="true" />
      <span className="au-skeleton__sr-only">{label}</span>
    </div>
  );
}
