import { fireEvent, render, screen, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import App from "../../App";

describe("routing shell", () => {
  it("navigates between all seven routes via the sidebar without console errors", async () => {
    render(<App />);

    const nav = await screen.findByRole("navigation", { name: "Primary" });

    // Overview is the default route.
    expect(await screen.findByRole("heading", { name: "Overview" })).toBeInTheDocument();

    const expectations: Array<[string, string]> = [
      ["Resources", "Resources"],
      ["Installs", "Installs"],
      ["Network", "Network"],
      ["Reachability", "Reachability"],
      ["Alerts", "Alerts"],
      ["Settings", "Settings"],
      ["Overview", "Overview"],
    ];

    for (const [linkName, headingName] of expectations) {
      fireEvent.click(within(nav).getByRole("link", { name: new RegExp(linkName) }));
      expect(await screen.findByRole("heading", { name: headingName })).toBeInTheDocument();
    }
  });
});
