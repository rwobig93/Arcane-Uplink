/**
 * Pure validation for the retention/sampling form fields (plan: "Tests:
 * vitest for ... settings form validation"). These fields are local UI
 * preferences today - see `RetentionSamplingSection.tsx`'s doc comment for
 * why they aren't wired to an IPC command yet - but the validation rules
 * themselves are the real contract the future Configure-tier command will
 * enforce, so they're worth getting right and testing now.
 */
export interface ValidationResult {
  valid: boolean;
  error?: string;
}

const MIN_RETENTION_DAYS = 1;
const MAX_RETENTION_DAYS = 365;

const MIN_SAMPLING_INTERVAL_MS = 250;
const MAX_SAMPLING_INTERVAL_MS = 60_000;

export function validateRetentionDays(value: number): ValidationResult {
  if (!Number.isFinite(value) || !Number.isInteger(value)) {
    return { valid: false, error: "Retention must be a whole number of days." };
  }
  if (value < MIN_RETENTION_DAYS || value > MAX_RETENTION_DAYS) {
    return {
      valid: false,
      error: `Retention must be between ${MIN_RETENTION_DAYS} and ${MAX_RETENTION_DAYS} days.`,
    };
  }
  return { valid: true };
}

/**
 * Local REST API port (item 5-4). Privileged ports are refused because the
 * agent runs as LocalSystem/root and could actually bind one; the API is
 * loopback-only either way (the bind address is not configurable - see
 * `docs/security/local-api-threat-model.md` T1). Port 0 is refused too: it
 * means "let the OS pick", which would leave the user with no stable port to
 * point a client at.
 */
export const MIN_LOCAL_API_PORT = 1024;
export const MAX_LOCAL_API_PORT = 65535;

export function validateLocalApiPort(value: number): ValidationResult {
  if (!Number.isFinite(value) || !Number.isInteger(value)) {
    return { valid: false, error: "Port must be a whole number." };
  }
  if (value < MIN_LOCAL_API_PORT || value > MAX_LOCAL_API_PORT) {
    return {
      valid: false,
      error: `Port must be between ${MIN_LOCAL_API_PORT} and ${MAX_LOCAL_API_PORT}.`,
    };
  }
  return { valid: true };
}

export function validateSamplingIntervalMs(value: number): ValidationResult {
  if (!Number.isFinite(value) || !Number.isInteger(value)) {
    return { valid: false, error: "Sampling interval must be a whole number of milliseconds." };
  }
  if (value < MIN_SAMPLING_INTERVAL_MS || value > MAX_SAMPLING_INTERVAL_MS) {
    return {
      valid: false,
      error: `Sampling interval must be between ${MIN_SAMPLING_INTERVAL_MS} and ${MAX_SAMPLING_INTERVAL_MS} ms.`,
    };
  }
  return { valid: true };
}
