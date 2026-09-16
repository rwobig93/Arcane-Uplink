import type { ReactNode } from "react";
import "./toast.css";

export type ToastTone = "neutral" | "success" | "warning" | "danger" | "info";

export interface ToastProps {
  tone?: ToastTone;
  title?: ReactNode;
  message: ReactNode;
  onDismiss?: () => void;
}

/** Presentational single toast; use `ToastProvider`/`useToast` to manage a stack. */
export function Toast({ tone = "neutral", title, message, onDismiss }: ToastProps) {
  return (
    <div className={`au-toast au-toast--${tone}`} role="status">
      <div className="au-toast__body">
        {title && <div className="au-toast__title">{title}</div>}
        <div className="au-toast__message">{message}</div>
      </div>
      {onDismiss && (
        <button
          type="button"
          className="au-toast__dismiss"
          onClick={onDismiss}
          aria-label="Dismiss"
        >
          &times;
        </button>
      )}
    </div>
  );
}
