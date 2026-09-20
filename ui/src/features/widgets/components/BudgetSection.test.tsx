import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { ThemeProvider } from "../../../design";
import { BudgetSection } from "./BudgetSection";

describe("BudgetSection", () => {
  it("does not mention the shared-feed startup cost with no open widgets", () => {
    render(
      <ThemeProvider>
        <BudgetSection openWidgets={0} />
      </ThemeProvider>,
    );
    expect(screen.getByText(/0 open widgets/)).toBeInTheDocument();
    expect(screen.queryByText(/shared live-data feed/)).not.toBeInTheDocument();
  });

  it("notes the one-time shared-feed startup cost once a widget is open, separate from the per-widget estimate", () => {
    render(
      <ThemeProvider>
        <BudgetSection openWidgets={1} />
      </ThemeProvider>,
    );
    expect(screen.getByText(/1 open widget:/)).toBeInTheDocument();
    expect(
      screen.getByText(/shared live-data feed - a one-time cost, not repeated per widget/),
    ).toBeInTheDocument();
  });
});
