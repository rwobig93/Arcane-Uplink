import type { ReactNode } from "react";

import "./icon.css";

export type IconName =
  | "overview"
  | "resources"
  | "installs"
  | "network"
  | "reachability"
  | "alerts"
  | "widgets"
  | "settings"
  | "about";

export interface IconProps {
  /** Which glyph to draw. */
  name: IconName;
  /** Rendered width/height in px (the icon is always square). Defaults to 20. */
  size?: number;
  /** Stroke width on the shared 24x24 grid. Defaults to 1.75 across the set. */
  strokeWidth?: number;
  className?: string;
}

/**
 * One 24x24 grid shared by the whole set so every glyph reads at the same
 * visual weight - see `GLYPHS` below. Each entry is a fragment of shape
 * elements only; sizing, stroke colour and stroke width all come from the
 * `<svg>` wrapper `Icon` renders, never from the shapes themselves (the
 * exception is the handful of small filled dots - a target's centre, an
 * alert's exclamation point, "about"'s dot - which set their own
 * `fill="currentColor"` so they read as solid points rather than rings).
 */
const GLYPHS: Record<IconName, ReactNode> = {
  overview: (
    <>
      <rect x="3" y="3" width="8" height="8" rx="1.2" />
      <rect x="13" y="3" width="8" height="8" rx="1.2" />
      <rect x="3" y="13" width="8" height="8" rx="1.2" />
      <rect x="13" y="13" width="8" height="8" rx="1.2" />
    </>
  ),
  resources: (
    <>
      <rect x="7" y="7" width="10" height="10" rx="1.2" />
      <rect x="10" y="10" width="4" height="4" rx="0.6" />
      <line x1="9" y1="7" x2="9" y2="3" />
      <line x1="15" y1="7" x2="15" y2="3" />
      <line x1="9" y1="17" x2="9" y2="21" />
      <line x1="15" y1="17" x2="15" y2="21" />
      <line x1="7" y1="9" x2="3" y2="9" />
      <line x1="7" y1="15" x2="3" y2="15" />
      <line x1="17" y1="9" x2="21" y2="9" />
      <line x1="17" y1="15" x2="21" y2="15" />
    </>
  ),
  installs: (
    <>
      <path d="M4 7.5 L12 3.5 L20 7.5 L20 16.5 L12 20.5 L4 16.5 Z" />
      <path d="M4 7.5 L12 11.5 L20 7.5" />
      <line x1="12" y1="11.5" x2="12" y2="20.5" />
    </>
  ),
  network: (
    <>
      <line x1="12" y1="14" x2="12" y2="5" />
      <line x1="12" y1="14" x2="5" y2="18" />
      <line x1="12" y1="14" x2="19" y2="18" />
      <circle cx="12" cy="14" r="2.2" />
      <circle cx="12" cy="5" r="1.7" />
      <circle cx="5" cy="18" r="1.7" />
      <circle cx="19" cy="18" r="1.7" />
    </>
  ),
  reachability: (
    <>
      <circle cx="12" cy="12" r="9" />
      <circle cx="12" cy="12" r="5.5" />
      <circle cx="12" cy="12" r="1.6" fill="currentColor" stroke="none" />
    </>
  ),
  alerts: (
    <>
      <path d="M12 3.5 L21.5 20 H2.5 Z" />
      <line x1="12" y1="9.5" x2="12" y2="14" />
      <circle cx="12" cy="17" r="0.9" fill="currentColor" stroke="none" />
    </>
  ),
  widgets: (
    <>
      <rect x="3" y="4" width="18" height="16" rx="1.5" />
      <line x1="10" y1="4" x2="10" y2="20" />
      <line x1="10" y1="12" x2="21" y2="12" />
    </>
  ),
  settings: (
    <>
      <circle cx="12" cy="12" r="8" />
      <circle cx="12" cy="12" r="3.2" />
      <line x1="20" y1="12" x2="22.5" y2="12" />
      <line x1="16" y1="18.93" x2="17.25" y2="21.09" />
      <line x1="8" y1="18.93" x2="6.75" y2="21.09" />
      <line x1="4" y1="12" x2="1.5" y2="12" />
      <line x1="8" y1="5.07" x2="6.75" y2="2.91" />
      <line x1="16" y1="5.07" x2="17.25" y2="2.91" />
    </>
  ),
  about: (
    <>
      <circle cx="12" cy="12" r="9" />
      <line x1="12" y1="11" x2="12" y2="16" />
      <circle cx="12" cy="7.5" r="1" fill="currentColor" stroke="none" />
    </>
  ),
};

/**
 * Small inline SVG icon set for the app shell (currently the sidebar nav).
 * Every glyph shares one 24x24 grid and stroke weight so the set reads as
 * one family; `Gauge` already established the pattern of hand-drawn SVG in
 * this design system, this just extends it to simple line glyphs.
 *
 * Purely decorative: `aria-hidden` and `focusable="false"` so it never
 * competes with a caller's own accessible name (a link's text, a
 * `Tooltip`'s label, an `aria-label`). Draws with `currentColor` so it
 * inherits colour from CSS like any other themed text/border.
 */
export function Icon({ name, size = 20, strokeWidth = 1.75, className }: IconProps) {
  return (
    <svg
      className={["au-icon", className].filter(Boolean).join(" ")}
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={strokeWidth}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
    >
      {GLYPHS[name]}
    </svg>
  );
}
