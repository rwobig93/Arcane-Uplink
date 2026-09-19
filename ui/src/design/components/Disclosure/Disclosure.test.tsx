import { fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { describe, expect, it } from "vitest";

import { Disclosure } from "./Disclosure";

function ControlledDisclosure() {
  const [open, setOpen] = useState(false);
  return (
    <Disclosure title="CPU cores" open={open} onToggle={setOpen}>
      <p>Core 0</p>
    </Disclosure>
  );
}

describe("Disclosure", () => {
  it("reflects the open prop via aria-expanded", () => {
    render(
      <Disclosure title="Memory" open onToggle={() => {}}>
        <p>Memory used</p>
      </Disclosure>,
    );
    expect(screen.getByRole("button", { name: "Memory" })).toHaveAttribute("aria-expanded", "true");
  });

  it("toggles open and closed when the trigger is clicked", () => {
    render(<ControlledDisclosure />);
    const trigger = screen.getByRole("button", { name: "CPU cores" });
    expect(trigger).toHaveAttribute("aria-expanded", "false");

    fireEvent.click(trigger);
    expect(trigger).toHaveAttribute("aria-expanded", "true");

    fireEvent.click(trigger);
    expect(trigger).toHaveAttribute("aria-expanded", "false");
  });
});
