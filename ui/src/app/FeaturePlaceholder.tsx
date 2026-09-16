import "./featurePlaceholder.css";

/**
 * Reusable placeholder rendered by every feature's `index.tsx` until that
 * feature's real UI is implemented (see `temp/todo/00-overview.md` phase 3
 * items). Kept as a single shared component so placeholders are visually
 * consistent and easy to find-and-replace later.
 */
export interface FeaturePlaceholderProps {
  /** Feature/route title, e.g. "Resources". */
  title: string;
  /** One-line description of what will live here. */
  description?: string;
}

export function FeaturePlaceholder({ title, description }: FeaturePlaceholderProps) {
  return (
    <section className="feature-placeholder">
      <h1>{title}</h1>
      <p>{description ?? `The ${title} view has not been implemented yet.`}</p>
    </section>
  );
}
