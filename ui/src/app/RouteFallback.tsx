import "./routeFallback.css";

/**
 * Shared `Suspense` fallback for every lazily-loaded route chunk (item 7-5):
 * the app shell itself and each feature page in `ui/src/app/routes.tsx`.
 * Deliberately plain markup with no design-system import, so it never pulls
 * in the shell's effects layer (OGL) while that layer's own chunk is still
 * loading - the whole point of splitting those chunks out.
 */
export function RouteFallback() {
  return (
    <div className="au-route-fallback" role="status" aria-live="polite">
      <p>Loading...</p>
    </div>
  );
}
