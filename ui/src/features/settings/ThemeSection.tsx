import { Panel, themeIds, themes, TIER_ORDER } from "../../design";
import type { EffectsTier } from "../../design";
import { useUiStore } from "../../app/store/uiStore";

const TIER_LABELS: Record<EffectsTier, string> = {
  full: "Full",
  reduced: "Reduced",
  minimal: "Minimal",
};

/** Theme selector (Arcane/Hologram/High Contrast) + effects-tier override. */
export function ThemeSection() {
  const themeId = useUiStore((s) => s.themeId);
  const setThemeId = useUiStore((s) => s.setThemeId);
  const effectsTierOverride = useUiStore((s) => s.effectsTierOverride);
  const setEffectsTierOverride = useUiStore((s) => s.setEffectsTierOverride);

  return (
    <Panel title="Appearance">
      <div className="au-settings-field">
        <label htmlFor="theme-select">Theme</label>
        <select
          id="theme-select"
          value={themeId}
          onChange={(e) => setThemeId(e.target.value as typeof themeId)}
        >
          {themeIds.map((id) => (
            <option key={id} value={id}>
              {themes[id].label}
            </option>
          ))}
        </select>
      </div>

      <div className="au-settings-field">
        <label htmlFor="effects-tier-select">Effects quality</label>
        <select
          id="effects-tier-select"
          value={effectsTierOverride ?? "auto"}
          onChange={(e) => {
            const value = e.target.value;
            setEffectsTierOverride(value === "auto" ? null : (value as EffectsTier));
          }}
        >
          <option value="auto">Auto (recommended)</option>
          {TIER_ORDER.slice()
            .reverse()
            .map((tier) => (
              <option key={tier} value={tier}>
                {TIER_LABELS[tier]}
              </option>
            ))}
        </select>
        <p className="au-settings-hint">
          Auto adjusts automatically based on measured frame rate (see
          `temp/research/spike-0-2-results.md`). Choosing a tier here only sets the starting point -
          the app can still step down for performance, and back up once it holds steady.
        </p>
      </div>
    </Panel>
  );
}
