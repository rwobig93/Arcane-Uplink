import { useState } from "react";

import { withTheme } from "../../../../.ladle/decorators";
import { Panel } from "../Panel/Panel";
import { RangePicker } from "./RangePicker";

export default { title: "RangePicker" };

// The 6-option `HistoryRangeId` shape used by resources/network/reachability
// today (`ui/src/features/*/lib/timeRanges.ts`), reproduced locally so this
// story never imports from `features/` (see 14-3's plan Decision 1).
const HISTORY_IDS = ["5m", "1h", "24h", "7d", "30d", "1y"] as const;
type HistoryId = (typeof HISTORY_IDS)[number];
const HISTORY_LABELS: Record<HistoryId, string> = {
  "5m": "5m",
  "1h": "1h",
  "24h": "24h",
  "7d": "7d",
  "30d": "30d",
  "1y": "1y",
};

// The 5-option `EventRangeId` shape used by installs today
// (`ui/src/features/installs/lib/eventRange.ts` - no `1y`).
const EVENT_IDS = ["5m", "1h", "24h", "7d", "30d"] as const;
type EventId = (typeof EVENT_IDS)[number];
const EVENT_LABELS: Record<EventId, string> = {
  "5m": "5m",
  "1h": "1h",
  "24h": "24h",
  "7d": "7d",
  "30d": "30d",
};

// Rendered inside a `Panel` (as every real caller does today) so the fixed
// active-button state is checked against the exact background it was
// previously invisible against (14-3's plan Context).
function HistoryRangeDemo() {
  const [value, setValue] = useState<HistoryId>("24h");
  return (
    <Panel title="History">
      <RangePicker
        ids={HISTORY_IDS}
        labels={HISTORY_LABELS}
        value={value}
        onChange={setValue}
        ariaLabel="History range"
      />
    </Panel>
  );
}

function EventRangeDemo() {
  const [value, setValue] = useState<EventId>("1h");
  return (
    <Panel title="Timeline">
      <RangePicker
        ids={EVENT_IDS}
        labels={EVENT_LABELS}
        value={value}
        onChange={setValue}
        ariaLabel="Timeline range"
      />
    </Panel>
  );
}

export const SixOptionHistoryRange = () => <HistoryRangeDemo />;
SixOptionHistoryRange.decorators = [withTheme("arcane")];

export const FiveOptionEventRange = () => <EventRangeDemo />;
FiveOptionEventRange.decorators = [withTheme("arcane")];

export const Hologram = () => <HistoryRangeDemo />;
Hologram.decorators = [withTheme("hologram")];

export const HighContrast = () => <HistoryRangeDemo />;
HighContrast.decorators = [withTheme("high-contrast")];
