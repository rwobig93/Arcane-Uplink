import {
  cloneElement,
  isValidElement,
  useEffect,
  useId,
  useRef,
  useState,
  type ReactElement,
} from "react";
import { createPortal } from "react-dom";

import { usePrefersReducedMotion } from "../../hooks/usePrefersReducedMotion";
import { resolveMotionDuration } from "../../tokens/motion";
import "./tooltip.css";

export interface TooltipProps {
  /** Text shown in the bubble and wired to the trigger via `aria-describedby`. */
  label: string;
  /**
   * The single trigger element (button, link, etc). Tooltip only clones it
   * to set `aria-describedby` (a plain string, no ref involved) - a
   * tooltip is a *description*, never an accessible *name*, so callers
   * that need a name for an icon-only trigger (e.g. a collapsed nav link)
   * must still set their own `aria-label` on it.
   */
  children: ReactElement;
  className?: string;
}

interface TooltipPosition {
  top: number;
  left: number;
}

interface DescribableProps {
  "aria-describedby"?: string;
}

/**
 * Reusable hover/focus tooltip. Portal-rendered to `document.body` (same
 * approach as `Modal`) and positioned from a live `getBoundingClientRect()`
 * rather than a CSS-anchored bubble inside the caller's own layout - that
 * way it can never be clipped by an ancestor's `overflow` (the sidebar
 * included), regardless of where the trigger sits in the tree. Opaque
 * background per the design system's usual rule for anything painted over
 * `EffectsLayer`'s animated canvas.
 *
 * Show/hide handlers and the measured ref live on a single non-visual
 * `<span>` wrapper that Tooltip renders itself (a literal JSX `ref`
 * attribute on an element it owns), rather than being merged onto the
 * child via `cloneElement` - `react-hooks/refs` flags any ref (or a
 * closure over one) passed as an argument to an external call, which
 * `cloneElement`'s second argument would be. `mouseenter`/`mouseleave` and
 * `focus`/`blur` all reach this wrapper from the real trigger inside it
 * (React's synthetic event system delegates enter/leave by tree
 * relationship, and `focus`/`blur` are implemented via the natively
 * bubbling `focusin`/`focusout`), so this is a purely non-visual sensor,
 * not a second interactive element.
 */
export function Tooltip({ label, children, className }: TooltipProps) {
  const id = useId();
  const wrapperRef = useRef<HTMLSpanElement | null>(null);
  const [position, setPosition] = useState<TooltipPosition | null>(null);
  const prefersReducedMotion = usePrefersReducedMotion();
  const visible = position !== null;

  const show = () => {
    const rect = wrapperRef.current?.getBoundingClientRect();
    setPosition(
      rect ? { top: rect.top + rect.height / 2, left: rect.right + 8 } : { top: 0, left: 0 },
    );
  };
  const hide = () => setPosition(null);

  useEffect(() => {
    if (!visible) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") hide();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [visible]);

  if (!isValidElement<DescribableProps>(children)) return children;

  const trigger = cloneElement(children, {
    "aria-describedby": visible ? id : children.props["aria-describedby"],
  });

  return (
    <span
      ref={wrapperRef}
      className="au-tooltip-trigger"
      onMouseEnter={show}
      onMouseLeave={hide}
      onFocus={show}
      onBlur={hide}
    >
      {trigger}
      {visible &&
        createPortal(
          <span
            id={id}
            role="tooltip"
            className={["au-tooltip", className].filter(Boolean).join(" ")}
            style={{
              top: position.top,
              left: position.left,
              animationDuration: resolveMotionDuration("fast", prefersReducedMotion),
            }}
          >
            {label}
          </span>,
          document.body,
        )}
    </span>
  );
}
