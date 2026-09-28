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
}: TargetFormModalProps) {
  const [values, setValues] = useState(initialValues);
  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState<{
    message: string;
    /**
     * Set only for a `PermissionDenied` rejection (`TargetMutationError`,
     * `useTargetMutations.ts`) - platform-specific copy from
     * `elevationGuidance()`.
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
          </div>
        )}

        <div className="au-reachability__form-actions">
          <button type="button" onClick={onCancel}>
            Cancel
          </button>
          <button type="submit" disabled={hasErrors || submitting}>
            {submitting ? "Saving..." : "Save"}
          </button>
        </div>
      </form>
    </Modal>
  );
}
