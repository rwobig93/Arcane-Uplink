import { useState } from "react";

import { withTheme } from "../../../../.ladle/decorators";
import { Combobox, type ComboboxOption } from "./Combobox";

export default { title: "Combobox" };

// The shape of the 17-6 consumer's metric series list - real names, not the
// stale `cpu.percent`-style placeholder the field used to show.
const SERIES_OPTIONS: ComboboxOption[] = [
  {
    value: "resources.cpu.total_pct",
    label: "CPU total %",
    description: "resources.cpu.total_pct",
  },
  {
    value: "resources.disk.read_bps[sda]",
    label: "Disk read (sda)",
    description: "resources.disk.read_bps[sda]",
  },
  {
    value: "resources.mem.used_pct",
    label: "Memory used %",
    description: "resources.mem.used_pct",
  },
  {
    value: "resources.net.rx_bps[eth0]",
    label: "Network receive (eth0)",
    description: "resources.net.rx_bps[eth0]",
  },
];

function StrictDemo() {
  const [value, setValue] = useState("");
  return (
    <Combobox
      id="combobox-strict"
      options={SERIES_OPTIONS}
      value={value}
      onChange={setValue}
      ariaLabel="Metric series"
      placeholder="Search series..."
      emptyMessage="No series found"
    />
  );
}

function CustomValueDemo() {
  const [value, setValue] = useState("resources.gpu.vram_used_pct");
  return (
    <Combobox
      id="combobox-custom"
      options={SERIES_OPTIONS}
      value={value}
      onChange={setValue}
      ariaLabel="Metric series"
      placeholder="Search series..."
      allowCustomValue
      emptyMessage="Not currently reporting - entering it is still allowed"
    />
  );
}

function LoadingDemo() {
  const [value, setValue] = useState("");
  return (
    <Combobox
      id="combobox-loading"
      options={[]}
      value={value}
      onChange={setValue}
      ariaLabel="Metric series"
      loading
    />
  );
}

export const Strict = () => <StrictDemo />;
Strict.decorators = [withTheme("arcane")];

export const AllowsCustomValue = () => <CustomValueDemo />;
AllowsCustomValue.decorators = [withTheme("arcane")];

export const Loading = () => <LoadingDemo />;
Loading.decorators = [withTheme("arcane")];

export const Hologram = () => <StrictDemo />;
Hologram.decorators = [withTheme("hologram")];

export const HighContrast = () => <StrictDemo />;
HighContrast.decorators = [withTheme("high-contrast")];
