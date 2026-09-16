import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import App from "../App";

describe("App", () => {
  it("renders the Overview placeholder without throwing", async () => {
    render(<App />);
    expect(await screen.findByRole("heading", { name: "Overview" })).toBeInTheDocument();
  });

  it("shows the degraded-mode banner when the agent is disconnected (default test mock)", async () => {
    render(<App />);
    expect(await screen.findByText("Agent not connected")).toBeInTheDocument();
  });
});
