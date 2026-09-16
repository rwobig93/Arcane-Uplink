import {
  CHECK_KIND_LABELS,
  CHECK_PLACEHOLDERS,
  defaultConditionsFor,
  DNS_RECORD_TYPES,
  MAX_CONDITIONS,
  type CheckFormValues,
  type CheckKindId,
} from "../lib/checkForm";

export interface CheckFieldsProps {
  values: CheckFormValues;
  onChange: (values: CheckFormValues) => void;
  /** First service-check validation error, from `validateTargetForm`. */
  error?: string;
}

const CHECK_KINDS: CheckKindId[] = ["None", "Http", "Tls", "Dns", "TcpPort"];

/**
 * Service check fields (item 5-2 step 12), rendered into
 * `TargetFormModal`'s `extraFields` extension point so item 3-4's form is
 * extended rather than restructured.
 *
 * Conditions are free text, one per line: the agent owns the condition DSL
 * and reports the offending token, so this form only nudges (placeholder
 * hints, a starting condition per kind) and never re-implements the parser.
 */
export function CheckFields({ values, onChange, error }: CheckFieldsProps) {
  const set = <K extends keyof CheckFormValues>(key: K, value: CheckFormValues[K]) =>
    onChange({ ...values, [key]: value });

  const changeKind = (kind: CheckKindId) =>
    onChange({
      ...values,
      kind,
      // Seed the suggested condition, but never overwrite what was typed.
      conditions: values.conditions.trim() === "" ? defaultConditionsFor(kind) : values.conditions,
    });

  return (
    <fieldset className="au-reachability__check-fields">
      <legend>Service check</legend>

      <label>
        Check type
        <select
          value={values.kind}
          onChange={(e) => changeKind(e.target.value as CheckKindId)}
          aria-label="Check type"
        >
          {CHECK_KINDS.map((kind) => (
            <option key={kind} value={kind}>
              {CHECK_KIND_LABELS[kind]}
            </option>
          ))}
        </select>
      </label>

      {values.kind === "None" ? (
        <p className="au-reachability__form-note" role="note">
          This target runs the standard ping/trace probe.
        </p>
      ) : (
        <>
          {values.kind === "Http" && (
            <>
              {values.urlSet ? (
                <div className="au-reachability__stored-url">
                  <span>URL: {values.storedUrl || "set"}</span>
                  <p className="au-reachability__form-note">
                    Credentials and query string are stored by the agent and never shown
                  </p>
                  <button
                    type="button"
                    onClick={() => onChange({ ...values, urlSet: false, url: "" })}
                  >
                    Replace URL
                  </button>
                </div>
              ) : (
                <>
                  <label>
                    URL
                    <input
                      value={values.url}
                      onChange={(e) => set("url", e.target.value)}
                      placeholder="https://example.com/health"
                    />
                  </label>
                  {values.storedUrl !== null && (
                    <button
                      type="button"
                      onClick={() => onChange({ ...values, urlSet: true, url: "" })}
                    >
                      Keep stored URL
                    </button>
                  )}
                </>
              )}
              <label>
                Method
                <select
                  value={values.method}
                  onChange={(e) => set("method", e.target.value as CheckFormValues["method"])}
                  aria-label="Method"
                >
                  <option value="Get">GET</option>
                  <option value="Head">HEAD</option>
                </select>
              </label>
            </>
          )}

          {values.kind === "Dns" && (
            <label>
              Record type
              <select
                value={values.record}
                onChange={(e) => set("record", e.target.value as CheckFormValues["record"])}
                aria-label="Record type"
              >
                {DNS_RECORD_TYPES.map((recordType) => (
                  <option key={recordType} value={recordType}>
                    {recordType.toUpperCase()}
                  </option>
                ))}
              </select>
            </label>
          )}

          {(values.kind === "Tls" || values.kind === "TcpPort") && (
            <label>
              Port
              <input
                value={values.port}
                onChange={(e) => set("port", e.target.value)}
                placeholder={values.kind === "Tls" ? "443" : "5432"}
              />
            </label>
          )}

          <label>
            Conditions (one per line, max {MAX_CONDITIONS})
            <textarea
              value={values.conditions}
              onChange={(e) => set("conditions", e.target.value)}
              rows={4}
              aria-label="Conditions"
            />
          </label>
          <p className="au-reachability__form-note">
            Available: {CHECK_PLACEHOLDERS[values.kind].join(" ")}
          </p>

          <label>
            <input
              type="checkbox"
              checked={values.allowPrivateNetworks}
              onChange={(e) => set("allowPrivateNetworks", e.target.checked)}
            />
            Allow private/LAN addresses (off by default - checks run from the privileged agent)
          </label>

          {values.kind === "Http" && (
            <label>
              <input
                type="checkbox"
                checked={values.allowPlaintextHttp}
                onChange={(e) => set("allowPlaintextHttp", e.target.checked)}
              />
              Allow plaintext http://
            </label>
          )}
        </>
      )}

      {error && <p className="au-reachability__field-error">{error}</p>}
    </fieldset>
  );
}
