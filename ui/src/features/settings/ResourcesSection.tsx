import { Panel } from "../../design";
import { usePillarQuery, type generated } from "../../app/ipc/pillars";
import { useUiStore } from "../../app/store/uiStore";
import { pickResourcesResponse, resourcesCommands } from "./resourcesClient";

type ResourceSnapshot = generated.resources.ResourceSnapshot;

/** `uiStore.overviewDisk`'s `null` (system disk) rendered as the empty option value. */
const SYSTEM_DISK_VALUE = "";

/**
 * Overview disk selection (item 20-18): which disk the Overview page's disk
 * ring shows I/O busy % for. Defaults to the system disk
 * (`DiskStats.is_system`, item 20-1) and is otherwise pinned to a mount
 * point chosen here. UI-only preference on `uiStore` - the agent does not
 * need to know which disk the overview happens to display.
 */
export function ResourcesSection() {
  const { data, loading, degraded } = usePillarQuery("resources", resourcesCommands.snapshot());
  const snapshot = pickResourcesResponse<ResourceSnapshot>(data, "Snapshot");
  const overviewDisk = useUiStore((s) => s.overviewDisk);
  const setOverviewDisk = useUiStore((s) => s.setOverviewDisk);

  // The stored value is a mount point, so a disk with none reported can't be selected.
  const disks = (snapshot?.disks ?? []).filter(
    (disk): disk is typeof disk & { mount_point: string } => disk.mount_point !== null,
  );

  return (
    <Panel title="Overview disk">
      <p className="au-settings-hint">
        The Overview page's disk ring shows I/O busy % for this disk. Defaults to the system disk.
      </p>
      {degraded ? (
        <p className="au-settings-hint">Connect to the agent to change this setting.</p>
      ) : (
        <div className="au-settings-field">
          <label htmlFor="overview-disk-select">Disk</label>
          <select
            id="overview-disk-select"
            value={overviewDisk ?? SYSTEM_DISK_VALUE}
            onChange={(e) =>
              setOverviewDisk(e.target.value === SYSTEM_DISK_VALUE ? null : e.target.value)
            }
          >
            <option value={SYSTEM_DISK_VALUE}>System disk (default)</option>
            {disks.map((disk) => (
              <option key={disk.mount_point} value={disk.mount_point}>
                {disk.mount_point}
                {disk.name && disk.name !== disk.mount_point ? ` (${disk.name})` : ""}
                {disk.is_system ? " - system disk" : ""}
              </option>
            ))}
          </select>
          {loading && <span>Loading...</span>}
        </div>
      )}
    </Panel>
  );
}
