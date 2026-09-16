import { Badge, EmptyState, Panel } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";

type TemperatureReading = generated.resources.TemperatureReading;
type GpuStats = generated.resources.GpuStats;
type ResourceCapabilities = generated.resources.ResourceCapabilities;

export interface TemperaturesPanelProps {
  temperatures: TemperatureReading[];
  gpus: GpuStats[];
  capabilities: ResourceCapabilities;
}

/**
 * Temps/fans panel (plan step 8). CPU/motherboard temperatures render
 * directly when available; when `capabilities.cpu_temps_requires` is set
 * (e.g. Windows without PawnIO - item 5-1), a "requires PawnIO" CTA card
 * links to `cpu_temps_action_url` instead, opened by the user, never
 * followed automatically. GPU temperatures are independent of PawnIO (item
 * 5-1's context) and render whenever a GPU reports one, even while the CPU
 * CTA is showing.
 */
export function TemperaturesPanel({ temperatures, gpus, capabilities }: TemperaturesPanelProps) {
  return (
    <div className="au-resources__temps">
      <Panel title="CPU / motherboard">
        {capabilities.temperatures_available && temperatures.length > 0 ? (
          <ul className="au-resources__temp-list">
            {temperatures.map((t) => (
              <li key={t.label}>
                <span>{t.label}</span>
                <span>{Math.round(t.celsius)}°C</span>
              </li>
            ))}
          </ul>
        ) : capabilities.cpu_temps_requires ? (
          <EmptyState
            title="CPU temperatures require an additional component"
            description={capabilities.cpu_temps_requires}
            action={
              capabilities.cpu_temps_action_url ? (
                <a
                  href={capabilities.cpu_temps_action_url}
                  target="_blank"
                  rel="noreferrer noopener"
                >
                  Get PawnIO
                </a>
              ) : undefined
            }
          />
        ) : (
          <EmptyState title="CPU temperatures are not available on this system" />
        )}
      </Panel>

      <Panel title="GPU">
        {gpus.length === 0 ? (
          <EmptyState title="No GPU detected" />
        ) : (
          <ul className="au-resources__temp-list">
            {gpus.map((g) => (
              <li key={g.index}>
                <span>{g.name}</span>
                <span>
                  {g.temperature_c === null ? (
                    <Badge tone="neutral">unknown</Badge>
                  ) : (
                    `${Math.round(g.temperature_c)}°C`
                  )}
                </span>
              </li>
            ))}
          </ul>
        )}
      </Panel>
    </div>
  );
}
