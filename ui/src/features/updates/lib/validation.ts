/**
 * Pure validation for the "Auto Update Allowed Hours" editor - mirrors
 * `ui/src/features/settings/validation.ts`'s `ValidationResult` shape.
 * `<input type="time">` only produces `HH:MM` through the native picker,
 * but a directly-set DOM value (or a stray edit) can still carry something
 * else, so this is checked before a save is allowed.
 */
export interface ValidationResult {
  valid: boolean;
  error?: string;
}

const TIME_INPUT_PATTERN = /^([01]\d|2[0-3]):[0-5]\d$/;

export function validateTimeInput(value: string): ValidationResult {
  if (!TIME_INPUT_PATTERN.test(value)) {
    return { valid: false, error: "Enter a valid time (HH:MM)." };
  }
  return { valid: true };
}
