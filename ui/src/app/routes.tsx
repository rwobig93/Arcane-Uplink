import type { RouteObject } from "react-router";

import AboutPage from "../features/about";
import AlertsPage from "../features/alerts";
import InstallsPage from "../features/installs";
import NetworkPage from "../features/network";
import OverviewPage from "../features/overview";
import ReachabilityPage from "../features/reachability";
import ResourcesPage from "../features/resources";
import SettingsPage from "../features/settings";

/**
 * Top-level route table. Owned by item 0-1; per
 * `temp/todo/00-overview.md` "Parallel lanes", this file is APPEND-ONLY for
 * later work items - each phase-3 UI item may add or adjust its own single
 * route entry (pointing at its own `ui/src/features/<feature>/` module) but
 * must never edit another item's entry.
 */
export const routes: RouteObject[] = [
  { path: "/", element: <OverviewPage /> },
  { path: "/resources", element: <ResourcesPage /> },
  { path: "/installs", element: <InstallsPage /> },
  { path: "/network", element: <NetworkPage /> },
  { path: "/reachability", element: <ReachabilityPage /> },
  { path: "/alerts", element: <AlertsPage /> },
  { path: "/settings", element: <SettingsPage /> },
  { path: "/about", element: <AboutPage /> },
];
