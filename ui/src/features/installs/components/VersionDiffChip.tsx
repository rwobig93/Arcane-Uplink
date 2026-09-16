import type { VersionDiff } from "../lib/timeline";

export interface VersionDiffChipProps {
  diff: VersionDiff;
}

/** `old -> new` version diff chip for an update event (plan step 4). */
export function VersionDiffChip({ diff }: VersionDiffChipProps) {
  return (
    <span className="au-installs__version-diff">
      {diff.from} -&gt; {diff.to}
    </span>
  );
}
