import { useState, type FormEvent, type ReactNode } from "react";

import { Modal } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { TargetMutationError } from "../hooks/useTargetMutations";
import {
  targetFormToTarget,
  validateTargetForm,
  type TargetFormErrors,
  type TargetFormValues,
} from "../lib/targetForm";

type ProbeModes = generated.reachability.ProbeModes;
type Target = generated.reachability.Target;

export interface TargetFormModalProps {
  open: boolean;
  initialValues: TargetFormValues;
  probeModesAvailable: ProbeModes | null;
  degradedReason: string | null;
  onCancel: () => void;
  onSubmit: (target: Target) => Promise<void>;
  /**
   * Extension point for item 5-2 (Gatus-style service check condition
   * fields): render extra fields for the target being edited here. `set`
   * writes one field back into the form's state and `errors` carries this
   * form's validation output, so extra fields edit and validate exactly like
   * the built-in ones.
   */
  extraFields?: (
    values: TargetFormValues,
    set: <K extends keyof TargetFormValues>(key: K, value: TargetFormValues[K]) => void,
    errors: TargetFormErrors,
  ) => ReactNode;
  /**
   * In-the-moment elevation consent (item 19-8). Present only where the
   * platform has one - Windows - so Linux, where polkit already prompts per
   * request at the same boundary, never renders this affordance at all.
   *
   * Offered only *after* a save has been refused by the elevation gate (that
   * is, when `elevationGuidance` is set on the error), never up front: the
   * user asked for a prompt when the action requires it, not a blanket one.
   * Resolves when the agent has accepted the save; rejects with the same
   * `TargetMutationError` shape as `onSubmit` otherwise, including when the
   * user dismisses the Windows prompt - in which case the form keeps every
   * value the user typed.
   */
  onElevatedSubmit?: (target: Target) => Promise<void>;
}

/**
 * Target create/edit form (plan step 3): host/protocol/port/interval/
 * threshold/IPv4-IPv6 fields with client-side validation, rejecting
 * submission until every error clears - including a protocol the active
 * capabilities can't probe (plan step 11).
 */
export function TargetFormModal({
  open,
  initialValues,
  probeModesAvailable,
  degradedReason,
  onCancel,
  onSubmit,
  extraFields,
  onElevatedSubmit,
}: TargetFormModalProps) {
  const [values, setValues] = useState(initialValues);
  const [submitting, setSubmitting] = useState(false);
  const [elevating, setElevating] = useState(false);
  const [submitError, setSubmitError] = useState<{
    message: string;
    /**
     * Set only for a `PermissionDenied` rejection (`TargetMutationError`,
     * `useTargetMutations.ts`) - platform-specific "who/why" copy from
     * `elevationGuidance()` plus the not-ICMP-specific note. Item 19-8's
     * in-the-moment elevation flow hangs off this exact field: its presence
     * is precisely "this failure is the elevation gate, offer to fix it",
     * distinct from every other error kind which never sets it.
     */
    elevationGuidance?: string;
  } | null>(null);
  const errors = validateTargetForm(values, probeModesAvailable);
  const hasErrors = Object.keys(errors).length > 0;

  const set = <K extends keyof TargetFormValues>(key: K, value: TargetFormValues[K]) =>
    setValues((prev) => ({ ...prev, [key]: value }));

  const reportFailure = (error: unknown) => {
    if (error instanceof TargetMutationError) {
      setSubmitError({ message: error.message, elevationGuidance: error.elevationGuidance });
    } else {
      setSubmitError({ message: error instanceof Error ? error.message : "Save failed" });
    }
  };

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    if (hasErrors) return;
    setSubmitting(true);
    setSubmitError(null);
    try {
      await onSubmit(targetFormToTarget(values));
    } catch (error) {
      reportFailure(error);
    } finally {
      setSubmitting(false);
    }
  };

  /**
   * Item 19-8. Deliberately does not touch `values`: whatever the outcome -
   * approved, dismissed, or refused by the agent afterwards - the form keeps
   * everything the user typed, so a cancelled prompt leaves them exactly
   * where they were.
   */
  const handleElevatedSubmit = async () => {
    if (!onElevatedSubmit || hasErrors) return;
    setElevating(true);
    setSubmitError(null);
    try {
      await onElevatedSubmit(targetFormToTarget(values));
    } catch (error) {
      reportFailure(error);
    } finally {
      setElevating(false);
    }
  };

  // Only after the elevation gate has actually refused a save, and only where
  // the platform has an in-the-moment consent flow (the parent passes
  // `onElevatedSubmit` only on Windows).
  const offerElevation = Boolean(onElevatedSubmit && submitError?.elevationGuidance);

  return (
    <Modal open={open} onClose={onCancel} title={values.id ? "Edit target" : "Add target"}>
      <form className="au-reachability__target-form" onSubmit={(e) => void handleSubmit(e)}>
        {degradedReason && (
          <p className="au-reachability__form-note" role="note">
            ICMP only in this mode ({degradedReason})
          </p>
        )}

        <label>
          Name
          <input value={values.name} onChange={(e) => set("name", e.target.value)} />
        </label>
        {errors.name && <p className="au-reachability__field-error">{errors.name}</p>}

        <label>
          Host
          <input value={values.host} onChange={(e) => set("host", e.target.value)} />
        </label>
        {errors.host && <p className="au-reachability__field-error">{errors.host}</p>}

        <label>
          Protocol
          <select
            value={values.protocol}
            onChange={(e) => set("protocol", e.target.value as TargetFormValues["protocol"])}
          >
            <option value="Icmp">ICMP</option>
            <option value="Tcp" disabled={probeModesAvailable ? !probeModesAvailable.tcp : false}>
              TCP
              {probeModesAvailable && !probeModesAvailable.tcp ? " (unavailable - ICMP only)" : ""}
            </option>
            <option value="Udp" disabled={probeModesAvailable ? !probeModesAvailable.udp : false}>
              UDP
              {probeModesAvailable && !probeModesAvailable.udp ? " (unavailable - ICMP only)" : ""}
            </option>
          </select>
        </label>
        {errors.protocol && <p className="au-reachability__field-error">{errors.protocol}</p>}

        {values.protocol !== "Icmp" && (
          <>
            <label>
              Port
              <input value={values.port} onChange={(e) => set("port", e.target.value)} />
            </label>
            {errors.port && <p className="au-reachability__field-error">{errors.port}</p>}
          </>
        )}

        <fieldset>
          <legend>Address family</legend>
          <label>
            <input
              type="checkbox"
              checked={values.ipv4}
              onChange={(e) => set("ipv4", e.target.checked)}
            />
            IPv4
          </label>
          <label>
            <input
              type="checkbox"
              checked={values.ipv6}
              onChange={(e) => set("ipv6", e.target.checked)}
            />
            IPv6
          </label>
        </fieldset>
        {errors.ipv4 && <p className="au-reachability__field-error">{errors.ipv4}</p>}

        <label>
          Ping interval (s)
          <input
            value={values.pingIntervalSecs}
            onChange={(e) => set("pingIntervalSecs", e.target.value)}
          />
        </label>
        {errors.pingIntervalSecs && (
          <p className="au-reachability__field-error">{errors.pingIntervalSecs}</p>
        )}

        <label>
          Trace interval (s)
          <input
            value={values.traceIntervalSecs}
            onChange={(e) => set("traceIntervalSecs", e.target.value)}
          />
        </label>
        {errors.traceIntervalSecs && (
          <p className="au-reachability__field-error">{errors.traceIntervalSecs}</p>
        )}

        <label>
          Ping count
          <input value={values.pingCount} onChange={(e) => set("pingCount", e.target.value)} />
        </label>
        {errors.pingCount && <p className="au-reachability__field-error">{errors.pingCount}</p>}

        <label>
          Timeout (ms)
          <input value={values.timeoutMs} onChange={(e) => set("timeoutMs", e.target.value)} />
        </label>
        {errors.timeoutMs && <p className="au-reachability__field-error">{errors.timeoutMs}</p>}

        <label>
          Max hops
          <input value={values.maxHops} onChange={(e) => set("maxHops", e.target.value)} />
        </label>
        {errors.maxHops && <p className="au-reachability__field-error">{errors.maxHops}</p>}

        <label>
          Consecutive failures before alert
          <input
            value={values.consecutiveFailures}
            onChange={(e) => set("consecutiveFailures", e.target.value)}
          />
        </label>
        {errors.consecutiveFailures && (
          <p className="au-reachability__field-error">{errors.consecutiveFailures}</p>
        )}

        <label>
          Latency threshold (ms, optional)
          <input value={values.latencyMs} onChange={(e) => set("latencyMs", e.target.value)} />
        </label>
        {errors.latencyMs && <p className="au-reachability__field-error">{errors.latencyMs}</p>}

        <label>
          Loss threshold (%, optional)
          <input value={values.lossPct} onChange={(e) => set("lossPct", e.target.value)} />
        </label>
        {errors.lossPct && <p className="au-reachability__field-error">{errors.lossPct}</p>}

        <label>
          <input
            type="checkbox"
            checked={values.enabled}
            onChange={(e) => set("enabled", e.target.checked)}
          />
          Enabled
        </label>

        {/* Extension point for item 5-2: Gatus-style HTTP/TLS/DNS/TCP check condition fields render here. */}
        {extraFields?.(values, set, errors)}

        {submitError && (
          <div className="au-reachability__field-error" role="alert">
            <p>{submitError.message}</p>
            {submitError.elevationGuidance && <p>{submitError.elevationGuidance}</p>}
            {offerElevation && (
              <button
                type="button"
                className="au-reachability__elevate"
                onClick={() => void handleElevatedSubmit()}
                disabled={hasErrors || elevating || submitting}
              >
                {elevating ? "Waiting for Windows..." : "Approve with Windows and save"}
              </button>
            )}
          </div>
        )}

        <div className="au-reachability__form-actions">
          <button type="button" onClick={onCancel}>
            Cancel
          </button>
          <button type="submit" disabled={hasErrors || submitting || elevating}>
            {submitting ? "Saving..." : "Save"}
          </button>
        </div>
      </form>
    </Modal>
  );
}
