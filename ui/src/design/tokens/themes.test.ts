import { describe, expect, it } from "vitest";

import { cssVarName, resolveThemeCssVars, resolveThemeToken, themeIds, themes } from "./themes";

describe("theme token resolution", () => {
  it("exposes exactly the four planned theme variants", () => {
    expect(themeIds.sort()).toEqual(["arcane", "high-contrast", "hologram", "runes"]);
  });

  it("resolveThemeToken looks up a dot-path colour token from a theme", () => {
    expect(resolveThemeToken(themes.arcane, "accent.primary")).toBe(
      themes.arcane.colors.accent.primary,
    );
    expect(resolveThemeToken(themes.hologram, "background.base")).toBe(
      themes.hologram.colors.background.base,
    );
  });

  it("resolveThemeToken throws on an unknown path instead of returning undefined", () => {
    expect(() => resolveThemeToken(themes.arcane, "not.a.real.token")).toThrow();
  });

  it("cssVarName converts a dot-path into the --au-color-* custom property name", () => {
    expect(cssVarName("background.base")).toBe("--au-color-background-base");
    expect(cssVarName("accent.primary")).toBe("--au-color-accent-primary");
  });

  it("resolveThemeCssVars produces a flat var map covering every nested colour group", () => {
    const vars = resolveThemeCssVars(themes.arcane);
    expect(vars["--au-color-background-base"]).toBe(themes.arcane.colors.background.base);
    expect(vars["--au-color-text-primary"]).toBe(themes.arcane.colors.text.primary);
    expect(vars["--au-color-status-danger"]).toBe(themes.arcane.colors.status.danger);
    // Top-level (non-grouped) colour token uses kebab-case, not raw camelCase.
    expect(vars["--au-color-focus-ring"]).toBe(themes.arcane.colors.focusRing);
    expect(vars["--au-color-focusRing"]).toBeUndefined();
  });

  it("resolveThemeCssVars includes the theme's ambient-glow intensity", () => {
    expect(resolveThemeCssVars(themes.arcane)["--au-glow-intensity"]).toBe("1");
    expect(resolveThemeCssVars(themes["high-contrast"])["--au-glow-intensity"]).toBe("0");
  });

  it("every theme resolves the same set of CSS variable names (no missing tokens in a variant)", () => {
    const [first, ...rest] = themeIds.map((id) =>
      Object.keys(resolveThemeCssVars(themes[id])).sort(),
    );
    for (const keys of rest) {
      expect(keys).toEqual(first);
    }
  });
});
