import { useEffect, useId, useRef, type ReactNode } from "react";
import { createPortal } from "react-dom";

import "./modal.css";

export interface ModalProps {
  open: boolean;
  onClose: () => void;
  title?: ReactNode;
  children?: ReactNode;
  footer?: ReactNode;
}

/** Portal-rendered dialog with ESC-to-close and backdrop-click-to-close. */
export function Modal({ open, onClose, title, children, footer }: ModalProps) {
  const titleId = useId();
  const dialogRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    document.addEventListener("keydown", onKeyDown);
    dialogRef.current?.focus();
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [open, onClose]);

  if (!open) return null;

  return createPortal(
    <div
      className="au-modal-backdrop"
      onMouseDown={(e) => e.target === e.currentTarget && onClose()}
    >
      <div
        className="au-modal"
        role="dialog"
        aria-modal="true"
        aria-labelledby={title ? titleId : undefined}
        ref={dialogRef}
        tabIndex={-1}
      >
        {title !== undefined && (
          <header className="au-modal__header">
            <h2 id={titleId} className="au-modal__title">
              {title}
            </h2>
            <button type="button" className="au-modal__close" onClick={onClose} aria-label="Close">
              &times;
            </button>
          </header>
        )}
        <div className="au-modal__body">{children}</div>
        {footer !== undefined && <footer className="au-modal__footer">{footer}</footer>}
      </div>
    </div>,
    document.body,
  );
}
