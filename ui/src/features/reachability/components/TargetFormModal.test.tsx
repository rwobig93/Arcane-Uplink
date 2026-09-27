import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { ThemeProvider } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { TargetMutationError } from "../hooks/useTargetMutations";
import { emptyTargetForm } from "../lib/targetForm";
import { TargetFormModal } from "./TargetFormModal";

type Target = generated.reachability.Target;

function renderModal(
  onSubmit: () => Promise<void> = async () => {},
  onElevatedSubmit?: (target: Target) => Promise<void>,
) {
  return render(
    <ThemeProvider>
      <TargetFormModal
        open
        initialValues={{ ...emptyTargetForm(), name: "db-1", host: "db.internal" }}
        probeModesAvailable={null}
        degradedReason={null}
        onCancel={() => {}}
        onSubmit={onSubmit}
        onElevatedSubmit={onElevatedSubmit}
      />
    </ThemeProvider>,
  );
}

/** The `PermissionDenied` rejection `ConsentGate::check` produces, as
 * `useTargetMutations` surfaces it: guidance present means "this was the
 * elevation gate". */
function deniedByTheElevationGate() {
  return new TargetMutationError(
    {
      kind: "rejected",
      code: "PermissionDenied",
      message:
        "this operation makes the agent send or probe on your behalf and requires an elevated administrator token",
    },
    "This requires Arcane Uplink itself to be running as an administrator. You can approve just this one action now.",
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

/**
 * Item 19-5's second defect: `TargetFormModal` used to set the raw
 * `error.message` from `onSubmit` straight into its submit-error state, so a
 * `PermissionDenied` rejection surfaced with no guidance at all - unlike
 * every other `Configure`-tier control in the app, which routes through
 * `useConfigureCommand` and shows `elevationGuidance()` alongside the raw
 * message. `onSubmit` here stands in for `useTargetMutations.upsertTarget`,
 * which now throws `TargetMutationError` for exactly this case.
 */
describe("TargetFormModal submit errors (19-5)", () => {
  it("renders actionable elevation guidance, not just the raw agent string, for a permission-denied save", async () => {
    const onSubmit = () =>
      Promise.reject(
        new TargetMutationError(
          {
            kind: "rejected",
            code: "PermissionDenied",
            message:
              "this operation makes the agent send or probe on your behalf and requires an elevated administrator token",
          },
          "This requires Arcane Uplink itself to be running as an administrator, not the agent. " +
            "This is not specific to ICMP - TCP, HTTP and DNS targets are refused the same way.",
        ),
      );
    renderModal(onSubmit);

    fireEvent.click(screen.getByRole("button", { name: "Save" }));

    const alert = await screen.findByRole("alert");
    // The raw agent string is still shown...
    expect(alert).toHaveTextContent(/requires an elevated administrator token/);
    // ...but no longer alone: actionable guidance is now attached, and it
    // names the app - the defect being fixed - never the agent.
    expect(alert).toHaveTextContent(/Arcane Uplink/);
    expect(alert).not.toHaveTextContent(/run.{0,20}agent.{0,30}administrator/i);
    // And it says this isn't an ICMP-only restriction.
    expect(alert).toHaveTextContent(/not specific to ICMP/i);
  });

  it("surfaces other error kinds normally, without inventing elevation guidance", async () => {
    const onSubmit = () =>
      Promise.reject(
        new TargetMutationError({
          kind: "rejected",
          code: "BadRequest",
          message: "Host is invalid",
        }),
      );
    renderModal(onSubmit);

    fireEvent.click(screen.getByRole("button", { name: "Save" }));

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Host is invalid");
    expect(alert).not.toHaveTextContent(/administrator/i);
    expect(alert).not.toHaveTextContent(/Arcane Uplink/);
  });

  it("still falls back to the plain error message for a non-pillar error", async () => {
    const onSubmit = () => Promise.reject(new Error("Save failed"));
    renderModal(onSubmit);

    fireEvent.click(screen.getByRole("button", { name: "Save" }));

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Save failed");
  });
});

/**
 * Item 19-8: in-the-moment elevation consent. The trigger is 19-5's typed
 * `elevationGuidance` field - "this failure was the elevation gate" - not a
 * match on the agent's error text, and the affordance exists only where the
 * platform has a consent flow (the parent passes `onElevatedSubmit` on
 * Windows only).
 */
describe("TargetFormModal in-the-moment elevation (19-8)", () => {
  const ELEVATE = /Approve with Windows and save/;

  it("offers the elevation path only after the elevation gate refuses a save", async () => {
    const onElevatedSubmit = vi.fn(async () => {});
    renderModal(() => Promise.reject(deniedByTheElevationGate()), onElevatedSubmit);

    // Nothing is offered up front - the user asked for a prompt only when the
    // action requires one.
    expect(screen.queryByRole("button", { name: ELEVATE })).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await screen.findByRole("alert");

    expect(screen.getByRole("button", { name: ELEVATE })).toBeInTheDocument();
    expect(onElevatedSubmit).not.toHaveBeenCalled();
  });

  it("does not offer it for any other failure", async () => {
    const onElevatedSubmit = vi.fn(async () => {});
    renderModal(
      () =>
        Promise.reject(
          new TargetMutationError({ kind: "rejected", code: "BadRequest", message: "bad host" }),
        ),
      onElevatedSubmit,
    );

    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await screen.findByRole("alert");

    expect(screen.queryByRole("button", { name: ELEVATE })).toBeNull();
  });

  /**
   * Linux: `ConsentGate::check` always allows a Unix peer because the
   * `Configure` tier already cost a polkit `auth_admin` check per request, so
   * `TargetManager` passes no `onElevatedSubmit` there. A Windows-shaped
   * flow must never appear.
   */
  it("renders nothing elevation-shaped when the platform has no consent flow", async () => {
    renderModal(() => Promise.reject(deniedByTheElevationGate()));

    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    const alert = await screen.findByRole("alert");

    expect(screen.queryByRole("button", { name: ELEVATE })).toBeNull();
    // The guidance itself still shows - that is 19-5's behaviour, unchanged.
    expect(alert).toHaveTextContent(/administrator/i);
  });

  it("sends the form's current values, not the initial ones, when approved", async () => {
    const onElevatedSubmit = vi.fn<(target: Target) => Promise<void>>(async () => {});
    renderModal(() => Promise.reject(deniedByTheElevationGate()), onElevatedSubmit);

    fireEvent.change(screen.getByLabelText("Host"), { target: { value: "edited.internal" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await screen.findByRole("alert");
    fireEvent.click(screen.getByRole("button", { name: ELEVATE }));

    await waitFor(() => expect(onElevatedSubmit).toHaveBeenCalledTimes(1));
    expect(onElevatedSubmit.mock.calls[0][0]).toMatchObject({ host: "edited.internal" });
  });

  /**
   * The outcome the brief calls out by name: a dismissed UAC prompt must
   * leave the user exactly where they were. Nothing typed is lost, no
   * success is implied, and the offer stays so they can try again.
   */
  it("keeps every form value and claims no success when the prompt is cancelled", async () => {
    const cancelled = new TargetMutationError(
      {
        kind: "failed",
        message: "Windows elevation was cancelled, so nothing was changed.",
      },
      "You can approve just this one action now.",
    );
    const onElevatedSubmit = vi.fn(() => Promise.reject(cancelled));
    renderModal(() => Promise.reject(deniedByTheElevationGate()), onElevatedSubmit);

    fireEvent.change(screen.getByLabelText("Host"), { target: { value: "kept.internal" } });
    fireEvent.change(screen.getByLabelText("Ping count"), { target: { value: "7" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await screen.findByRole("alert");
    fireEvent.click(screen.getByRole("button", { name: ELEVATE }));

    const alert = await screen.findByText(/cancelled/i);
    expect(alert).toBeInTheDocument();
    expect(screen.getByLabelText("Host")).toHaveValue("kept.internal");
    expect(screen.getByLabelText("Ping count")).toHaveValue("7");
    expect(screen.getByLabelText("Name")).toHaveValue("db-1");
    // Still offered: cancelling is retryable, unlike a refusal.
    expect(screen.getByRole("button", { name: ELEVATE })).toBeInTheDocument();
    // And the form is usable again.
    expect(screen.getByRole("button", { name: "Save" })).not.toBeDisabled();
  });

  /**
   * "Approved, but the agent refused it" is its own outcome: the elevation
   * worked, so prompting again would only reach the same answer. The error
   * carries no guidance, and the offer disappears.
   */
  it("stops offering the prompt when the agent refused the elevated action", async () => {
    const rejected = new TargetMutationError({
      kind: "rejected",
      code: "Rejected",
      message: "the agent was reached with your approval but refused the change",
    });
    const onElevatedSubmit = vi.fn(() => Promise.reject(rejected));
    renderModal(() => Promise.reject(deniedByTheElevationGate()), onElevatedSubmit);

    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await screen.findByRole("alert");
    fireEvent.click(screen.getByRole("button", { name: ELEVATE }));

    await screen.findByText(/refused the change/);
    expect(screen.queryByRole("button", { name: ELEVATE })).toBeNull();
  });
});
