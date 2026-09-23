import { NavLink } from "react-router";

import { Tooltip } from "../../design";
import { SidebarUpdateFooter } from "../../features/updates/components/SidebarUpdateFooter";
import { useUiStore } from "../store/uiStore";
import "./sidebar.css";

interface NavEntry {
  to: string;
  label: string;
  glyph: string;
}

/**
 * Persistent nav for the seven routes from `ui/src/app/routes.tsx` (plan
 * step 3). Kept in one hand-written list rather than deriving it from the
 * route table, since route `path`/label/icon triples aren't part of that
 * (append-only) file's contract - adding a nav entry for a new pillar route
 * is a one-line addition here, not a routes.tsx change.
 */
const NAV_ENTRIES: NavEntry[] = [
  { to: "/", label: "Overview", glyph: "◈" },
  { to: "/resources", label: "Resources", glyph: "▤" },
  { to: "/installs", label: "Installs", glyph: "▣" },
  { to: "/network", label: "Network", glyph: "⬡" },
  { to: "/reachability", label: "Reachability", glyph: "◉" },
  { to: "/alerts", label: "Alerts", glyph: "⚠" },
  { to: "/widgets", label: "Widgets", glyph: "◫" },
  { to: "/settings", label: "Settings", glyph: "⚙" },
  { to: "/about", label: "About", glyph: "ℹ" },
];

export function Sidebar() {
  const collapsed = useUiStore((s) => s.sidebarCollapsed);
  const toggleSidebar = useUiStore((s) => s.toggleSidebar);

  return (
    <nav className={`au-sidebar ${collapsed ? "au-sidebar--collapsed" : ""}`} aria-label="Primary">
      <button
        type="button"
        className="au-sidebar__toggle"
        onClick={toggleSidebar}
        aria-label={collapsed ? "Expand sidebar" : "Collapse sidebar"}
      >
        {collapsed ? "»" : "«"}
      </button>
      <ul className="au-sidebar__list">
        {NAV_ENTRIES.map((entry) => {
          const link = (
            <NavLink
              to={entry.to}
              end={entry.to === "/"}
              aria-label={collapsed ? entry.label : undefined}
              className={({ isActive }) =>
                `au-sidebar__link ${isActive ? "au-sidebar__link--active" : ""}`
              }
            >
              <span className="au-sidebar__glyph" aria-hidden="true">
                {entry.glyph}
              </span>
              {!collapsed && <span className="au-sidebar__label">{entry.label}</span>}
            </NavLink>
          );
          return (
            <li key={entry.to}>
              {collapsed ? <Tooltip label={entry.label}>{link}</Tooltip> : link}
            </li>
          );
        })}
      </ul>
      <SidebarUpdateFooter />
    </nav>
  );
}
