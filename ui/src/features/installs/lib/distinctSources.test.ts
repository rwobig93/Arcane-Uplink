import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { distinctSourceKinds } from "./distinctSources";

type PackageRecord = generated.installs.PackageRecord;

function record(source: PackageRecord["source"]): Pick<PackageRecord, "source"> {
  return { source };
}

describe("distinctSourceKinds", () => {
  it("returns an empty list for no records", () => {
    expect(distinctSourceKinds([])).toEqual([]);
  });

  it("dedupes repeated source kinds, ordered alphabetically by label", () => {
    const result = distinctSourceKinds([
      record("Winget"),
      record("Dpkg"),
      record("Winget"),
      record("Flatpak"),
    ]);

    // Labels: Winget -> "winget", Dpkg -> "dpkg/apt", Flatpak -> "Flatpak" -
    // alphabetical by label puts dpkg/apt, then Flatpak, then winget.
    expect(result).toEqual(["Dpkg", "Flatpak", "Winget"]);
  });

  it("keeps distinct Other variants separate and includes them", () => {
    const result = distinctSourceKinds([
      record({ Other: "CustomStoreA" }),
      record({ Other: "CustomStoreB" }),
      record({ Other: "CustomStoreA" }),
    ]);

    expect(result).toEqual(
      expect.arrayContaining([{ Other: "CustomStoreA" }, { Other: "CustomStoreB" }]),
    );
    expect(result).toHaveLength(2);
  });
});
