import { fireEvent, render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { afterEach, describe, expect, it } from "vitest";

import { useUiStore } from "../store/uiStore";
import { Sidebar } from "./Sidebar";

const NAV_LABELS = [
  "Overview",
  "Resources",
  "Installs",
  "Network",
  "Reachability",
  "Alerts",
  "Widgets",
  "Settings",
  "About",
];

function renderSidebar() {
  return render(
    <MemoryRouter>
      <Sidebar />
    </MemoryRouter>,
  );
}

afterEach(() => {
  useUiStore.setState({ sidebarCollapsed: false });
});

describe("Sidebar", () => {
  it("collapsed: every nav link has an accessible name equal to its label", () => {
    useUiStore.setState({ sidebarCollapsed: true });
    renderSidebar();

    for (const label of NAV_LABELS) {
      expect(screen.getByRole("link", { name: label })).toBeInTheDocument();
    }
  });

  it("collapsed: hovering or focusing a nav link shows the tooltip with the entry's label", () => {
    useUiStore.setState({ sidebarCollapsed: true });
    renderSidebar();

    const overviewLink = screen.getByRole("link", { name: "Overview" });
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();

    fireEvent.focus(overviewLink);
    expect(screen.getByRole("tooltip")).toHaveTextContent("Overview");
    expect(overviewLink.getAttribute("aria-describedby")).toBe(screen.getByRole("tooltip").id);

    fireEvent.blur(overviewLink);
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();

    const resourcesLink = screen.getByRole("link", { name: "Resources" });
    fireEvent.mouseEnter(resourcesLink);
    expect(screen.getByRole("tooltip")).toHaveTextContent("Resources");
  });

  it("expanded: the visible label text is rendered and no tooltip is attached", () => {
    renderSidebar();

    expect(screen.getByText("Overview")).toBeInTheDocument();
    const overviewLink = screen.getByRole("link", { name: "Overview" });

    fireEvent.focus(overviewLink);
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();
    expect(overviewLink).not.toHaveAttribute("aria-describedby");
  });
});
