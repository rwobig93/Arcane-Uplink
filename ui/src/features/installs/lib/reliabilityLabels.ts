import type { generated } from "../../../app/ipc/pillars";

type ReliabilityKind = generated.installs.ReliabilityKind;

const LABELS: Record<ReliabilityKind, string> = {
  Crash: "Crash",
  Hang: "Hang",
  InstallFailure: "Install failure",
};

export function reliabilityKindLabel(kind: ReliabilityKind): string {
  return LABELS[kind];
}
