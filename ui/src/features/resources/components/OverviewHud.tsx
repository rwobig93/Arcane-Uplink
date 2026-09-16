import type uPlot from "uplot";

import { Gauge, TimeSeries } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { useSparklineBuffer } from "../hooks/useSparklineBuffer";
import {
  cpuPercent,
  diskPercent,
  gpuPercent,
  memoryPercent,
  networkPercent,
} from "../lib/overviewMetrics";

type ResourceSnapshot = generated.resources.ResourceSnapshot;

export interface OverviewHudProps {
  snapshot: ResourceSnapshot | null;
}

interface RingSpec {
  key: string;
  label: string;
  value: number | null;
  status: "success" | "warning" | "danger" | "info";
}

function statusFor(value: number | null): "success" | "warning" | "danger" | "info" {
  if (value === null) return "info";
  if (value >= 90) return "danger";
  if (value >= 70) return "warning";
  return "success";
}

function sparklineData(buffer: number[]): uPlot.AlignedData {
  return [buffer.map((_, i) => i), buffer];
}

/** One gauge ring + sparkline (plan step 4). */
function ResourceRing({ spec }: { spec: RingSpec }) {
  const buffer = useSparklineBuffer(spec.value);
  return (
    <div className="au-resources__ring">
      <Gauge
        value={spec.value ?? 0}
        label={spec.label}
        status={spec.status}
        loading={spec.value === null}
      />
      <TimeSeries
        data={sparklineData(buffer)}
        series={[{ label: spec.label }]}
        height={40}
        empty={buffer.length < 2}
        emptyMessage=""
      />
    </div>
  );
}

/**
 * Overview HUD (plan step 4): `Gauge` rings for CPU/mem/disk/net/GPU with
 * small sparklines underneath, fed by the 1s live subscription. GPU is
 * omitted (not zero-filled) on machines with no reported GPU.
 */
export function OverviewHud({ snapshot }: OverviewHudProps) {
  const rings: RingSpec[] = [
    {
      key: "cpu",
      label: "CPU",
      value: cpuPercent(snapshot),
      status: statusFor(cpuPercent(snapshot)),
    },
    {
      key: "memory",
      label: "Memory",
      value: memoryPercent(snapshot),
      status: statusFor(memoryPercent(snapshot)),
    },
    {
      key: "disk",
      label: "Disk",
      value: diskPercent(snapshot),
      status: statusFor(diskPercent(snapshot)),
    },
    {
      key: "network",
      label: "Network",
      value: networkPercent(snapshot),
      status: statusFor(networkPercent(snapshot)),
    },
  ];
  const gpu = gpuPercent(snapshot);
  if (snapshot && snapshot.gpus.length > 0) {
    rings.push({ key: "gpu", label: "GPU", value: gpu, status: statusFor(gpu) });
  }

  return (
    <div className="au-resources__hud">
      {rings.map((spec) => (
        <ResourceRing key={spec.key} spec={spec} />
      ))}
    </div>
  );
}
