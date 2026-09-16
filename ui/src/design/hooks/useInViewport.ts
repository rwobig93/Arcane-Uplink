import { useEffect, useRef, useState } from "react";

/**
 * `IntersectionObserver`-backed "is this element currently on screen"
 * flag, per spike 0-2 mitigation #5 ("pause offscreen work" - chart-tick
 * timers, map/deck.gl repaint, animated edges for panels scrolled out of
 * view). Components like `TimeSeries` use this to stop their update
 * interval instead of ticking data nobody can see.
 */
export function useInViewport<T extends HTMLElement>(
  rootMargin = "200px",
): [React.RefObject<T | null>, boolean] {
  const ref = useRef<T | null>(null);
  const [inViewport, setInViewport] = useState(true);

  useEffect(() => {
    const el = ref.current;
    if (!el || typeof IntersectionObserver === "undefined") return;
    const observer = new IntersectionObserver(([entry]) => setInViewport(entry.isIntersecting), {
      rootMargin,
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [rootMargin]);

  return [ref, inViewport];
}
