import "./statusGlyph.css";

export type StatusGlyphTone = "success" | "warning" | "danger" | "info" | "neutral";

export interface StatusGlyphProps {
  tone?: StatusGlyphTone;
  label?: string;
  /** Pulses to indicate an actively-changing state (respects reduced motion globally). */
  pulse?: boolean;
}

/** A small status dot/glyph, e.g. for table rows or inline status text. */
export function StatusGlyph({ tone = "neutral", label, pulse }: StatusGlyphProps) {
  return (
    <span className="au-status-glyph" role={label ? "status" : undefined} aria-label={label}>
      <span
        className={`au-status-glyph__dot au-status-glyph__dot--${tone} ${pulse ? "au-status-glyph__dot--pulse" : ""}`}
        aria-hidden="true"
      />
      {label && <span className="au-status-glyph__label">{label}</span>}
    </span>
  );
}
