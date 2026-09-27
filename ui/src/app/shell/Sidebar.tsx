import { NavLink } from "react-router";

import { Icon, Tooltip, type IconName } from "../../design";
import { SidebarUpdateFooter } from "../../features/updates/components/SidebarUpdateFooter";
import { useUiStore } from "../store/uiStore";
import "./sidebar.css";

interface NavEntry {
  to: string;
  label: string;
  icon: IconName;
}

/** Icon size in px: bigger than the old inherited 0.85rem text glyph in both
 * states, and bigger again when collapsed since the 56px rail has the room
 * and that is the specific "too small" complaint. */
const ICON_SIZE_EXPANDED = 20;
const ICON_SIZE_COLLAPSED = 28;

/**
 * Persistent nav for the seven routes from `ui/src/app/routes.tsx` (plan
 * step 3). Kept in one hand-written list rather than deriving it from the
 * route table, since route `path`/label/icon triples aren't part of that
 * (append-only) file's contract - adding a nav entry for a new pillar route
 * is a one-line addition here, not a routes.tsx change.
 */
const NAV_ENTRIES: NavEntry[] = [
  { to: "/", label: "Overview", icon: "overview" },
  { to: "/resources", label: "Resources", icon: "resources" },
  { to: "/installs", label: "Installs", icon: "installs" },
  { to: "/network", label: "Network", icon: "network" },
  { to: "/reachability", label: "Reachability", icon: "reachability" },
  { to: "/alerts", label: "Alerts", icon: "alerts" },
  { to: "/widgets", label: "Widgets", icon: "widgets" },
  { to: "/settings", label: "Settings", icon: "settings" },
  { to: "/about", label: "About", icon: "about" },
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
              <Icon
                name={entry.icon}
                size={collapsed ? ICON_SIZE_COLLAPSED : ICON_SIZE_EXPANDED}
                className="au-sidebar__glyph"
              />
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
