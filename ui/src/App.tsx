import { lazy, Suspense } from "react";
import { QueryClientProvider } from "@tanstack/react-query";
import { createBrowserRouter, RouterProvider } from "react-router";

import { routes, standaloneRoutes } from "./app/routes";
import { queryClient } from "./app/store/queryClient";
import { RouteFallback } from "./app/RouteFallback";
import "./App.css";

// `AppShell` is `React.lazy`-loaded (item 7-5) because it statically pulls
// in the design system's effects layer (OGL) via the design barrel. A
// widget window navigates straight to `/widget/:id`, which never matches
// this pathless layout route, so its `import()` - and the effects chunk -
// is never triggered there.
const AppShell = lazy(() => import("./app/shell/AppShell").then((m) => ({ default: m.AppShell })));

// `routes.tsx` (owned by `ui/src/app/routes.tsx`'s append-only contract,
// see CONTRIBUTING.md) stays a flat `{ path, element }` list so future
// phase-3 items can keep appending one entry each; the persistent
// titlebar/sidebar/degraded-mode shell is applied here via a pathless
// layout route instead of restructuring that file.
// `standaloneRoutes` (widget windows) sit beside the shell, not inside it.
const router = createBrowserRouter([
  {
    element: (
      <Suspense fallback={<RouteFallback />}>
        <AppShell />
      </Suspense>
    ),
    children: routes,
  },
  ...standaloneRoutes,
]);

function App() {
  return (
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  );
}

export default App;
