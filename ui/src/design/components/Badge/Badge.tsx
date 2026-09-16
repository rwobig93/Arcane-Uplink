import type { ReactNode } from "react";
import "./badge.css";

export type BadgeTone = "neutral" | "success" | "warning" | "danger" | "info";

export interface BadgeProps {
  children: ReactNode;
  tone?: BadgeTone;
}

export function Badge({ children, tone = "neutral" }: BadgeProps) {
  return <span className={`au-badge au-badge--${tone}`}>{children}</span>;
}
