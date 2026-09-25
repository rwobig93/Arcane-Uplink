import { withTheme } from "../../../../.ladle/decorators";
import { createDataTableColumnHelper, DataTable } from "./DataTable";

export default { title: "DataTable" };

interface HostRow {
  id: string;
  host: string;
  status: string;
  cpu: number;
}

const columnHelper = createDataTableColumnHelper<HostRow>();
const columns = [
  columnHelper.accessor("host", { header: "Host", size: 160 }),
  columnHelper.accessor("status", { header: "Status", size: 120 }),
  columnHelper.accessor("cpu", {
    header: "CPU %",
    size: 90,
    cell: (info) => `${info.getValue()}%`,
  }),
];

const rows: HostRow[] = Array.from({ length: 200 }, (_, i) => ({
  id: `host-${i}`,
  host: `arcane-node-${i.toString().padStart(3, "0")}`,
  status: i % 7 === 0 ? "offline" : "online",
  cpu: Math.round(10 + Math.random() * 80),
}));

export const Arcane = () => <DataTable data={rows} columns={columns} getRowId={(r) => r.id} />;
Arcane.decorators = [withTheme("arcane")];

export const Hologram = () => (
  <DataTable data={rows} columns={columns} getRowId={(r) => r.id} height={300} />
);
Hologram.decorators = [withTheme("hologram")];

export const HighContrast = () => (
  <DataTable data={rows} columns={columns} getRowId={(r) => r.id} />
);
HighContrast.decorators = [withTheme("high-contrast")];

export const Empty = () => <DataTable data={[]} columns={columns} emptyMessage="No hosts" />;
Empty.decorators = [withTheme("arcane")];

interface AutoWidthRow {
  id: string;
  code: string;
  description: string;
  owner: string;
}

const autoWidthColumnHelper = createDataTableColumnHelper<AutoWidthRow>();
// Deliberately no explicit `size` on any column (14-5) - demonstrates the default auto-width
// behaviour every real DataTable consumer gets for free: a short numeric-ish column ("Code")
// stays narrow, a column with a long header and long content ("Description") grows, and both
// clamp within the component's min/max bounds rather than following TanStack's flat 150px
// default or growing unbounded.
const autoWidthColumns = [
  autoWidthColumnHelper.accessor("code", { header: "Code" }),
  autoWidthColumnHelper.accessor("description", {
    header: "Description of what this alert rule actually does",
  }),
  autoWidthColumnHelper.accessor("owner", { header: "Owner" }),
];

const autoWidthRows: AutoWidthRow[] = Array.from({ length: 50 }, (_, i) => ({
  id: `rule-${i}`,
  code: `R-${i.toString().padStart(3, "0")}`,
  description:
    i % 5 === 0
      ? "A short one"
      : `Alerts when process CPU usage exceeds threshold for host group ${i} over a sustained window`,
  owner: i % 2 === 0 ? "ops" : "sec",
}));

export const AutoWidth = () => (
  <DataTable data={autoWidthRows} columns={autoWidthColumns} getRowId={(r) => r.id} />
);
AutoWidth.decorators = [withTheme("arcane")];
