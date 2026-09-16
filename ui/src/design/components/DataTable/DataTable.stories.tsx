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
