import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { themes } from "../../tokens/themes";
import { ThemeProvider } from "../../theme/ThemeProvider";
import { Modal } from "./Modal";

// Regression test for plan item 14-1: Modal is `createPortal(..., document.body)`,
// which is a *sibling* of ThemeProvider's `.au-theme-root` wrapper, not a
// descendant, so `var(--au-color-*)` references in modal.css used to resolve
// to nothing (transparent background, black-on-transparent text). jsdom does
// not resolve `var()` references in `getComputedStyle` at all (confirmed by
// hand: `getComputedStyle(...).background` stays the literal string
// `"var(--au-color-background-raised)"` even with the fix applied, matching
// the `theme-contrast.test.tsx` note that jsdom's computed-style CSS support
// is unreliable) - so this asserts on the lower-level, still-real signal per
// the plan's documented fallback: `document.documentElement.style` (what
// `ThemeProvider` now writes to for every portal in the document) actually
// carries the active theme's resolved value.
describe("Modal theming (portal scope)", () => {
  it("makes the active theme's colours resolvable at document.documentElement, so the portalled .au-modal's var(--au-color-*) rules have something to resolve against", () => {
    render(
      <ThemeProvider defaultThemeId="arcane">
        <Modal open onClose={() => {}} title="Confirm">
          <p>Are you sure?</p>
        </Modal>
      </ThemeProvider>,
    );

    expect(screen.getByRole("dialog")).toBeInTheDocument();
    expect(document.documentElement.style.getPropertyValue("--au-color-background-raised")).toBe(
      themes.arcane.colors.background.raised,
    );
    expect(document.documentElement.style.getPropertyValue("--au-color-text-primary")).toBe(
      themes.arcane.colors.text.primary,
    );
  });
});

// Regression test for plan item 14-14/14-20: 14-1 fixed the *variables*
// (above), but every rule in `../../theme/controls.css` was written
// `.au-theme-root input`, `.au-theme-root select`, `.au-theme-root button`
// etc - an ancestor combinator. A portalled `.au-modal` is a *sibling* of
// `.au-theme-root`, not a descendant (`closest(".au-theme-root")` is
// `null`, confirmed below and by `TargetFormModal.test.tsx`), so those
// selectors structurally could never match it no matter what 14-1 did to
// the custom-property values themselves - the fields stayed unthemed
// (white background, default border, native scrollbar).
//
// Why this is falsifiable and not vacuous: jsdom does not resolve `var()`
// in `getComputedStyle` (see the note above and `theme-contrast.test.tsx`),
// so asserting on computed style would pass trivially either way. Instead,
// vitest.config.ts sets `css: true`, which makes jsdom parse the real
// `controls.css` text into an actual `CSSStyleSheet` with real
// `CSSStyleRule`s (not a mock/no-op) - so this asks the DOM itself, via the
// standard `Element.matches(selectorText)`, whether each rule's selector
// actually matches the portalled control. With the pre-14-20
// `.au-theme-root input`/`select`/`button` selectors this is `false`
// (proven by the revert-check in temp/finished/14-20-...md); after the fix
// (global, unscoped selectors) it is `true`.
describe("Modal form controls theming (portal selector scope)", () => {
  it("finds controls.css rules whose selector actually matches inputs/selects/buttons portalled outside .au-theme-root", () => {
    render(
      <ThemeProvider defaultThemeId="arcane">
        <Modal
          open
          onClose={() => {}}
          title="Add target"
          footer={
            <button type="button" id="modal-cancel">
              Cancel
            </button>
          }
        >
          <input id="modal-input" defaultValue="host.example" />
          <select id="modal-select" defaultValue="a">
            <option value="a">A</option>
          </select>
        </Modal>
      </ThemeProvider>,
    );

    const input = document.getElementById("modal-input") as HTMLInputElement;
    const select = document.getElementById("modal-select") as HTMLSelectElement;
    const cancelButton = document.getElementById("modal-cancel") as HTMLButtonElement;

    // Precondition: these controls really are outside `.au-theme-root`, so
    // any rule that requires it as an ancestor cannot reach them.
    expect(input.closest(".au-theme-root")).toBeNull();
    expect(select.closest(".au-theme-root")).toBeNull();
    expect(cancelButton.closest(".au-theme-root")).toBeNull();

    const rules = Array.from(document.styleSheets).flatMap((sheet) =>
      Array.from(sheet.cssRules).filter(
        (rule): rule is CSSStyleRule => rule instanceof CSSStyleRule,
      ),
    );
    expect(rules.length).toBeGreaterThan(0);

    const matchesSomeRule = (el: Element, backgroundVar: string) =>
      rules.some(
        (rule) =>
          rule.style.background.includes(backgroundVar) &&
          (() => {
            try {
              return el.matches(rule.selectorText);
            } catch {
              return false;
            }
          })(),
      );

    expect(matchesSomeRule(input, "--au-color-background-base")).toBe(true);
    expect(matchesSomeRule(select, "--au-color-background-base")).toBe(true);
    expect(matchesSomeRule(cancelButton, "--au-color-background-raised")).toBe(true);
  });
});
