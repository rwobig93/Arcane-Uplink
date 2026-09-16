import type { generated } from "../../../app/ipc/pillars";

type PackageSourceKind = generated.installs.PackageSourceKind;
type NamedSourceKind = Exclude<PackageSourceKind, { Other: string }>;

/**
 * Every named `PackageSourceKind` variant, for source-filter UI and tests -
 * excludes the open-ended `{ Other: string }` variant, which has no fixed
 * label. `NAMED_LABELS` being a `Record<NamedSourceKind, string>` makes this
 * list exhaustive at compile time: adding a generated variant without a
 * label here is a type error.
 */
export const KNOWN_SOURCE_KINDS: NamedSourceKind[] = [
  "WindowsRegistry",
  "Msi",
  "Msix",
  "Winget",
  "Chocolatey",
  "Scoop",
  "Dpkg",
  "Dnf",
  "Pacman",
  "Zypper",
  "Snap",
  "Flatpak",
  "PackageKit",
  "AppImage",
  "RpmOstree",
];

const NAMED_LABELS: Record<NamedSourceKind, string> = {
  WindowsRegistry: "Windows Registry",
  Msi: "MSI",
  Msix: "MSIX",
  Winget: "winget",
  Chocolatey: "Chocolatey",
  Scoop: "Scoop",
  Dpkg: "dpkg/apt",
  Dnf: "dnf",
  Pacman: "pacman",
  Zypper: "zypper",
  Snap: "Snap",
  Flatpak: "Flatpak",
  PackageKit: "PackageKit",
  AppImage: "AppImage",
  RpmOstree: "rpm-ostree",
};

/** Human-readable label for any `PackageSourceKind`, named or `Other`. */
export function sourceLabel(source: PackageSourceKind): string {
  if (typeof source === "object") return source.Other;
  return NAMED_LABELS[source];
}

/** Stable string key for a `PackageSourceKind`, for de-duping/comparison. */
export function sourceKey(source: PackageSourceKind): string {
  return typeof source === "object" ? `Other:${source.Other}` : source;
}
