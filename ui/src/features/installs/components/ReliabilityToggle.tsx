export interface ReliabilityToggleProps {
  /** `InstallsCapabilities.reliability_available`. */
  available: boolean;
  enabled: boolean;
  onChange: (enabled: boolean) => void;
}

/**
 * Toggle for the Windows reliability/crash overlay (plan step 6) - rendered
 * only when the agent reports `reliability_available`; otherwise a short
 * explanation is shown instead of a toggle that would never do anything
 * (never on a non-Windows/no-agent build, per success criteria).
 */
export function ReliabilityToggle({ available, enabled, onChange }: ReliabilityToggleProps) {
  if (!available) {
    return (
      <p className="au-installs__reliability-note">
        Reliability/crash overlay unavailable - Windows Application log crash/hang/installer-failure
        events could not be read on this system.
      </p>
    );
  }

  return (
    <label className="au-installs__reliability-toggle">
      <input
        type="checkbox"
        checked={enabled}
        onChange={(event) => onChange(event.target.checked)}
      />
      Show reliability/crash overlay
    </label>
  );
}
