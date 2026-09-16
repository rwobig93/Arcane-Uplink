import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { useState } from "react";

import { emptyCheckForm, type CheckFormValues } from "../lib/checkForm";
import { CheckFields } from "./CheckFields";

/** Stateful wrapper, for the cases that need to drive an edit. */
function Harness({ initial }: { initial?: Partial<CheckFormValues> }) {
  const [values, setValues] = useState<CheckFormValues>({ ...emptyCheckForm(), ...initial });
  return <CheckFields values={values} onChange={setValues} />;
}

/**
 * Controlled render of one check kind. Deliberately not `rerender` of the
 * stateful `Harness`: its `useState` initialiser only runs on first mount, so
 * re-rendering it with a different kind would keep showing the first one.
 */
function show(kind: CheckFormValues["kind"]) {
  return render(<CheckFields values={{ ...emptyCheckForm(), kind }} onChange={() => {}} />);
}

describe("CheckFields", () => {
  it("shows no check fields until a check type is selected", () => {
    render(<Harness />);
    expect(screen.getByText(/standard ping\/trace probe/)).toBeInTheDocument();
    expect(screen.queryByLabelText("Conditions")).not.toBeInTheDocument();
  });

  it("seeds the suggested condition when a type is picked, without overwriting typed text", () => {
    render(<Harness />);
    fireEvent.change(screen.getByLabelText("Check type"), { target: { value: "Http" } });
    const conditions = screen.getByLabelText("Conditions");
    expect(conditions).toHaveValue("[STATUS] == 200");

    fireEvent.change(conditions, { target: { value: "[STATUS] == 204" } });
    fireEvent.change(screen.getByLabelText("Check type"), { target: { value: "Tls" } });
    expect(screen.getByLabelText("Conditions")).toHaveValue("[STATUS] == 204");
  });

  it("renders only the fields the selected check type needs", () => {
    const http = show("Http");
    expect(screen.getByText("URL")).toBeInTheDocument();
    expect(screen.queryByText("Port")).not.toBeInTheDocument();
    http.unmount();

    const tcp = show("TcpPort");
    expect(screen.getByText("Port")).toBeInTheDocument();
    expect(screen.queryByText("URL")).not.toBeInTheDocument();
    tcp.unmount();

    const dns = show("Dns");
    expect(screen.getByLabelText("Record type")).toBeInTheDocument();
    expect(screen.queryByText("Port")).not.toBeInTheDocument();
    dns.unmount();
  });

  it("lists the placeholders the selected check type can populate", () => {
    render(<Harness initial={{ kind: "Tls" }} />);
    expect(screen.getByText(/\[CERTIFICATE_EXPIRATION\]/)).toBeInTheDocument();
    expect(screen.queryByText(/\[STATUS\]/)).not.toBeInTheDocument();
  });

  it("defaults both network opt-ins to off and only offers plaintext http for HTTP", () => {
    const http = show("Http");
    expect(screen.getByLabelText(/Allow private\/LAN addresses/)).not.toBeChecked();
    expect(screen.getByLabelText(/Allow plaintext http/)).not.toBeChecked();
    http.unmount();

    const dns = show("Dns");
    expect(screen.getByLabelText(/Allow private\/LAN addresses/)).toBeInTheDocument();
    expect(screen.queryByLabelText(/Allow plaintext http/)).not.toBeInTheDocument();
    dns.unmount();
  });

  it("reports every edit to its owner", () => {
    const onChange = vi.fn();
    render(<CheckFields values={{ ...emptyCheckForm(), kind: "TcpPort" }} onChange={onChange} />);
    fireEvent.change(screen.getByLabelText("Conditions"), {
      target: { value: "[CONNECTED] == true" },
    });
    expect(onChange).toHaveBeenCalledWith(
      expect.objectContaining({ kind: "TcpPort", conditions: "[CONNECTED] == true" }),
    );
  });

  it("shows a stored URL only in redacted form until the user replaces it", () => {
    const stored = "https://api.example.com:8443/v1/health";
    render(<Harness initial={{ kind: "Http", urlSet: true, storedUrl: stored }} />);
    expect(screen.getByText(`URL: ${stored}`)).toBeInTheDocument();
    expect(screen.queryByPlaceholderText("https://example.com/health")).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Replace URL" }));
    const input = screen.getByPlaceholderText("https://example.com/health");
    expect(input).toHaveValue("");

    fireEvent.change(input, { target: { value: "https://status.example.org/ping" } });
    fireEvent.click(screen.getByRole("button", { name: "Keep stored URL" }));
    expect(screen.getByText(`URL: ${stored}`)).toBeInTheDocument();
  });

  it("offers no keep option for a URL that was never stored", () => {
    render(<Harness initial={{ kind: "Http" }} />);
    expect(screen.getByPlaceholderText("https://example.com/health")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Keep stored URL" })).not.toBeInTheDocument();
  });

  it("renders the validation error it is given", () => {
    render(
      <CheckFields
        values={{ ...emptyCheckForm(), kind: "Http" }}
        onChange={() => {}}
        error="URL is required"
      />,
    );
    expect(screen.getByText("URL is required")).toBeInTheDocument();
  });
});
