import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import { describe, expect, it, vi } from "vitest";

import type { UiStorageHealth } from "../ipc/types";
import { StoragePersistenceBanner } from "./StoragePersistenceBanner";
import { deriveStoragePersistenceNotice } from "./storagePersistence";

/** The real LevelDB line the host reports, with the user's path replaced. */
const CORRUPTION_LINE =
  "2026/09/23-22:09:17.743 43d0 (ignoring error) .../000003.log: dropping 6490 bytes; " +
  "Corruption: checksum mismatch";

const STORE_PATH = String.raw`C:\Users\example\AppData\Local\dev.arcaneuplink.app\...\Local Storage`;

function health(overrides: Partial<UiStorageHealth> = {}): UiStorageHealth {
  return {
    durability: "durable",
    detail: null,
    storePath: STORE_PATH,
    resetPending: false,
    resetApplied: false,
    movedTo: null,
    resetReason: null,
    ...overrides,
  };
}

/** Answers `ui_storage_health`, and records every reset request. */
function mockHost(initial: UiStorageHealth, afterReset?: UiStorageHealth) {
  const resetRequests = vi.fn();
  mockIPC((cmd) => {
    if (cmd === "ui_storage_health") return initial;
    if (cmd === "ui_storage_request_reset") {
      resetRequests();
      return afterReset ?? { ...initial, resetPending: true };
    }
    return undefined;
  });
  return resetRequests;
}

describe("deriveStoragePersistenceNotice", () => {
  it("says nothing when the store is durable", () => {
    expect(deriveStoragePersistenceNotice(health())).toBeNull();
  });

  it("says nothing when the host could not inspect the store", () => {
    // Linux/WebKitGTK, or a first launch. Silence is the honest answer -
    // "unknown" must never be rendered as either healthy or broken.
    expect(
      deriveStoragePersistenceNotice(health({ durability: "unknown", storePath: null })),
    ).toBeNull();
  });

  it("offers the reset only while the fault is live and unscheduled", () => {
    const broken = deriveStoragePersistenceNotice(
      health({ durability: "notDurable", detail: CORRUPTION_LINE }),
    );
    expect(broken?.offerReset).toBe(true);

    const scheduled = deriveStoragePersistenceNotice(
      health({ durability: "notDurable", detail: CORRUPTION_LINE, resetPending: true }),
    );
    expect(scheduled?.offerReset).toBe(false);
    expect(scheduled?.headline).toMatch(/next time/i);
  });

  it("reports an unresolved path as '-' rather than inventing one", () => {
    const notice = deriveStoragePersistenceNotice(
      health({ durability: "notDurable", detail: null, storePath: null }),
    );
    expect(notice?.path).toBe("-");
  });

  it("reports the completed reset, and that nothing was deleted", () => {
    const notice = deriveStoragePersistenceNotice(
      health({ resetApplied: true, movedTo: `${STORE_PATH}.unreadable-20260924-132313` }),
    );
    expect(notice?.tone).toBe("info");
    expect(notice?.body).toMatch(/nothing was deleted/i);
    expect(notice?.path).toContain("unreadable-");
  });
});

describe("StoragePersistenceBanner", () => {
  it("renders nothing on a healthy profile", async () => {
    mockHost(health());
    render(<StoragePersistenceBanner />);
    await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
  });

  it("warns, and shows the storage engine's own line as the evidence", async () => {
    mockHost(health({ durability: "notDurable", detail: CORRUPTION_LINE }));
    render(<StoragePersistenceBanner />);

    expect(await screen.findByText("UI preferences are not being saved")).toBeInTheDocument();
    expect(screen.getByText(new RegExp(CORRUPTION_LINE.slice(-40)))).toBeInTheDocument();
  });

  it("schedules the reset on an explicit click, and never wipes anything itself", async () => {
    const resetRequests = mockHost(health({ durability: "notDurable", detail: CORRUPTION_LINE }));
    render(<StoragePersistenceBanner />);

    const button = await screen.findByRole("button", { name: "Reset preference store" });
    expect(resetRequests).not.toHaveBeenCalled();
    fireEvent.click(button);

    expect(resetRequests).toHaveBeenCalledTimes(1);
    expect(await screen.findByText(/Preferences will be reset the next time/i)).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Reset preference store" }),
    ).not.toBeInTheDocument();
  });

  it("tells the user after a reset actually happened, with where the old store went", async () => {
    mockHost(health({ resetApplied: true, movedTo: `${STORE_PATH}.unreadable-20260924-132313` }));
    render(<StoragePersistenceBanner />);

    expect(await screen.findByText("Local UI preferences were reset")).toBeInTheDocument();
    expect(screen.getByText(/unreadable-20260924-132313/)).toBeInTheDocument();
  });

  it("can be dismissed for this launch without touching localStorage", async () => {
    mockHost(health({ durability: "notDurable", detail: CORRUPTION_LINE }));
    render(<StoragePersistenceBanner />);

    fireEvent.click(await screen.findByRole("button", { name: "Dismiss" }));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    // The dismissal must not be remembered in the very store that is broken.
    expect(window.localStorage.length).toBe(0);
  });

  it("stays silent when the host cannot answer at all", async () => {
    mockIPC(() => Promise.reject(new Error("no host")));
    render(<StoragePersistenceBanner />);
    await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
  });
});
