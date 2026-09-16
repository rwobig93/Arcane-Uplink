import { Badge } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { sourceLabel } from "../lib/sourceLabels";

type PackageSourceKind = generated.installs.PackageSourceKind;

export interface SourceBadgeProps {
  source: PackageSourceKind;
}

/** Badge for one `PackageSourceKind` (plan step 3: "badge per source"). */
export function SourceBadge({ source }: SourceBadgeProps) {
  return <Badge tone="neutral">{sourceLabel(source)}</Badge>;
}
