import { useId, type ReactNode } from "react";

import { usePrefersReducedMotion } from "../../hooks/usePrefersReducedMotion";
import { resolveMotionDuration } from "../../tokens/motion";
import "./disclosure.css";

export interface DisclosureProps {
  title: ReactNode;
  children?: ReactNode;
  /** Controlled open state - callers own persistence (session state,
   * default-collapsed sub-sections, etc). */
  open: boolean;
  onToggle: (open: boolean) => void;
  className?: string;
}

/**
 * Accessible expand/collapse section: a `button` with `aria-expanded`
 * driving a `grid-template-rows` height animation (no JS measurement, so it
 * always matches content size) that collapses to `0ms` under
 * `prefers-reduced-motion`. Chrome (background/border/header type) matches
 * `Panel`.
 */
export function Disclosure({ title, children, open, onToggle, className }: DisclosureProps) {
  const contentId = useId();
  const prefersReducedMotion = usePrefersReducedMotion();

  return (
    <section className={["au-disclosure", className].filter(Boolean).join(" ")} data-open={open}>
      <button
        type="button"
        className="au-disclosure__trigger"
        aria-expanded={open}
        aria-controls={contentId}
        onClick={() => onToggle(!open)}
      >
        <span className="au-disclosure__chevron" aria-hidden="true" />
        <span className="au-disclosure__title">{title}</span>
      </button>
      <div
        id={contentId}
        className="au-disclosure__content"
        style={{ transitionDuration: resolveMotionDuration("base", prefersReducedMotion) }}
      >
        <div className="au-disclosure__body">
          <div className="au-disclosure__inner">{children}</div>
        </div>
      </div>
    </section>
  );
}
