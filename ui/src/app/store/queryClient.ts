import { QueryClient } from "@tanstack/react-query";

/**
 * Single shared `QueryClient`. IPC-derived queries never poll (`refetchInterval`
 * is unused throughout this module) - they're kept fresh by Tauri event
 * subscriptions pushing directly into the cache instead, so retry/staleness
 * defaults here mostly matter for the one-shot initial `invoke()` read.
 */
export const queryClient = new QueryClient({
  defaultOptions: {
    queries: {
      retry: 1,
      staleTime: Infinity,
      refetchOnWindowFocus: false,
    },
  },
});
