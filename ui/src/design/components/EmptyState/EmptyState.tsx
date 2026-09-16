import type { ReactNode } from "react";
import "./emptyState.css";

export interface EmptyStateProps {
  icon?: ReactNode;
  title: ReactNode;
  description?: ReactNode;
  action?: ReactNode;
}

/** Standard "nothing to show" placeholder for panels/tables/charts. */
export function EmptyState({ icon, title, description, action }: EmptyStateProps) {
  return (
    <div className="au-empty-state">
      {icon && <div className="au-empty-state__icon">{icon}</div>}
      <div className="au-empty-state__title">{title}</div>
      {description && <div className="au-empty-state__description">{description}</div>}
      {action && <div className="au-empty-state__action">{action}</div>}
    </div>
  );
}
