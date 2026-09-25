import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { ThemeProvider } from "../../../design";
import { emptyTargetForm } from "../lib/targetForm";
import { TargetFormModal } from "./TargetFormModal";

function renderModal() {
  return render(
    <ThemeProvider>
      <TargetFormModal
        open
        initialValues={emptyTargetForm()}
        probeModesAvailable={null}
        degradedReason={null}
        onCancel={() => {}}
        onSubmit={async () => {}}
      />
    </ThemeProvider>,
  );
}

/**
 * Verification for 14-14 (not a local fix - see plan Decisions 1-3):
 * `TargetFormModal` already correctly used the shared `<Modal>`; the bug it
 * inherited was `Modal`'s `createPortal(..., document.body)` sitting as a
 * *sibling* of `.au-theme-root`, not a descendant, so anything scoped under
 * `.au-theme-root` never reached it. Item 14-1 fixed this by mirroring the
 * theme's `--au-color-*` custom properties onto `document.documentElement`
 * (`ThemeProvider.tsx`) in addition to `.au-theme-root`'s own inline style -
 * `document.documentElement` is an ancestor of every node in the document,
 * portalled or not, so any rule that reads a `--au-color-*` var directly
 * (no `.au-theme-root` ancestor requirement) now resolves inside the portal
 * too. `modal.css`'s chrome rules (`.au-modal`, `.au-modal__title`,
 * `.au-modal__close`, `.au-modal__footer`) are written exactly that way, so
 * the modal's own background/border/text colours are fixed.
 */
describe("TargetFormModal theming (14-1 verification)", () => {
  it("is portalled outside .au-theme-root, and the theme vars it needs are mirrored onto documentElement", () => {
    renderModal();
    const modal = document.querySelector(".au-modal") as HTMLElement;
    expect(modal).not.toBeNull();
    // Confirms the portal-scope bug's precondition still holds structurally
    // (the modal really is outside `.au-theme-root`) - this is what made the
    // bug possible, and is not itself something 14-14 or 14-1 changed.
    expect(modal.closest(".au-theme-root")).toBeNull();
    // Confirms 14-1's actual fix: the vars `.au-modal`'s CSS reads are
    // present on `documentElement`, reachable from anywhere in the
    // document including this portal.
    expect(
      getComputedStyle(document.documentElement).getPropertyValue("--au-color-background-raised"),
    ).not.toBe("");
    expect(
      getComputedStyle(document.documentElement).getPropertyValue("--au-color-text-primary"),
    ).not.toBe("");
  });

  /**
   * Residual gap, confirmed NOT local to this feature (plan Context/
   * Decisions - do not fix here): `controls.css`'s form-control rules
   * (`.au-theme-root input`, `.au-theme-root select`, `.au-theme-root
   * button`, `.au-theme-root ::-webkit-scrollbar`) are all written with a
   * literal `.au-theme-root` ancestor combinator, unlike `modal.css`'s
   * chrome rules. `document.documentElement` now carrying the vars (14-1's
   * fix) does not change which elements those *ancestor* selectors match -
   * a portalled field is still not a descendant of `.au-theme-root`, so
   * these rules structurally cannot match it no matter what 14-1 does to
   * the vars themselves. This is item 14-1's own known follow-up (per its
   * plan), tracked separately - this test only documents that the fields
   * remain outside the scope those rules require, which is the mechanism
   * that will need to change (either the rules or the portal target) for
   * this to resolve.
   */
  it("form fields remain outside .au-theme-root, so controls.css's ancestor-scoped rules still cannot reach them", () => {
    renderModal();
    const nameInput = screen.getByLabelText("Name");
    const protocolSelect = screen.getByLabelText("Protocol");
    const cancelButton = screen.getByRole("button", { name: "Cancel" });

    expect(nameInput.closest(".au-theme-root")).toBeNull();
    expect(protocolSelect.closest(".au-theme-root")).toBeNull();
    expect(cancelButton.closest(".au-theme-root")).toBeNull();
  });
});
