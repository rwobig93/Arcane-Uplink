import { QueryClientProvider } from "@tanstack/react-query";
import { createBrowserRouter, RouterProvider } from "react-router";

import { routes, standaloneRoutes } from "./app/routes";
import { queryClient } from "./app/store/queryClient";
import { AppShell } from "./app/shell/AppShell";
import "./App.css";

// `routes.tsx` (owned by `ui/src/app/routes.tsx`'s append-only contract,
// see CONTRIBUTING.md) stays a flat `{ path, element }` list so future
// phase-3 items can keep appending one entry each; the persistent
// titlebar/sidebar/degraded-mode shell is applied here via a pathless
// layout route instead of restructuring that file.
// `standaloneRoutes` (widget windows) sit beside the shell, not inside it.
const router = createBrowserRouter([
  { element: <AppShell />, children: routes },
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
