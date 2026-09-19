import { lazy, Suspense, type ReactNode } from "react";
import type { RouteObject } from "react-router";

import { RouteFallback } from "./RouteFallback";
import WidgetHost from "../features/widgets/host/WidgetHost";

// Every feature page is `React.lazy`-loaded (item 7-5) so its chunk - and
// anything heavy it pulls in (maplibre/deck.gl via Network, uPlot via
// Installs/Resources, ...) - is only fetched when that route actually
// renders inside `AppShell`. `/widget/:id` never matches any of these
// routes, so a widget window's script never fetches these chunks at all.
const AboutPage = lazy(() => import("../features/about"));
const AlertsPage = lazy(() => import("../features/alerts"));
const InstallsPage = lazy(() => import("../features/installs"));
const NetworkPage = lazy(() => import("../features/network"));
const OverviewPage = lazy(() => import("../features/overview"));
const ReachabilityPage = lazy(() => import("../features/reachability"));
const ResourcesPage = lazy(() => import("../features/resources"));
const SettingsPage = lazy(() => import("../features/settings"));
const WidgetsPage = lazy(() => import("../features/widgets"));

function withFallback(element: ReactNode): ReactNode {
  return <Suspense fallback={<RouteFallback />}>{element}</Suspense>;
}

/**
 * Top-level route table. Owned by item 0-1; per
 * `temp/todo/00-overview.md` "Parallel lanes", this file is APPEND-ONLY for
 * later work items - each phase-3 UI item may add or adjust its own single
 * route entry (pointing at its own `ui/src/features/<feature>/` module) but
 * must never edit another item's entry.
 */
export const routes: RouteObject[] = [
  { path: "/", element: withFallback(<OverviewPage />) },
  { path: "/resources", element: withFallback(<ResourcesPage />) },
  { path: "/installs", element: withFallback(<InstallsPage />) },
  { path: "/network", element: withFallback(<NetworkPage />) },
  { path: "/reachability", element: withFallback(<ReachabilityPage />) },
  { path: "/alerts", element: withFallback(<AlertsPage />) },
  { path: "/settings", element: withFallback(<SettingsPage />) },
  { path: "/about", element: withFallback(<AboutPage />) },
  { path: "/widgets", element: withFallback(<WidgetsPage />) },
];

/**
 * Routes rendered without the app shell (no titlebar, sidebar, effects
 * layer): `/widget/:id` is the whole content of a frameless `widget-<id>`
 * window (item 6-13). `WidgetHost` stays a static import - it is the whole
 * content of that window and must render immediately, not behind a
 * `Suspense` flicker - and it must not itself import feature pages, the
 * app shell, or the design system's effects barrel (item 7-5). Append-only
 * like `routes`.
 */
export const standaloneRoutes: RouteObject[] = [{ path: "/widget/:id", element: <WidgetHost /> }];
