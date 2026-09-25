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

  // Regression test for plan item 17-2: `.au-disclosure__content` collapses
  // via `grid-template-rows: 0fr`, but the element that actually clips it
  // (`overflow: hidden`) used to be `.au-disclosure__body`, which also
  // carried `padding: 0 1rem 1rem`. Padding cannot be negative, so the
  // clipping box floored at 16px tall no matter how far the grid row
  // collapsed, and because top padding was `0`, the first 16px of content
  // rendered inside that floor and stayed visible.
  //
  // jsdom does no layout, so this cannot assert on a measured pixel height -
  // it asks the DOM the same structural question a layout engine would need
  // answered correctly: does the element carrying `overflow: hidden` have
  // zero vertical padding? It reads the component's own `disclosure.css`
  // (parsed into a real `CSSStyleSheet` by `vitest.config.ts`'s `css: true`)
  // and matches rules against the live element via `Element.matches`,
  // reusing the technique from the Modal portal-theming tests (14-20).
  it("keeps the overflow:hidden clipping element free of vertical padding, so a collapsed section cannot show a sliver of content", () => {
    render(
      <Disclosure title="CPU cores" open={false} onToggle={() => {}}>
        <p>Core 0</p>
      </Disclosure>,
    );

    const trigger = screen.getByRole("button", { name: "CPU cores" });
    const content = document.getElementById(trigger.getAttribute("aria-controls") ?? "");
    expect(content).not.toBeNull();
    const clippingElement = content?.firstElementChild;
    expect(clippingElement).not.toBeNull();

    const rules = Array.from(document.styleSheets).flatMap((sheet) =>
      Array.from(sheet.cssRules).filter(
        (rule): rule is CSSStyleRule => rule instanceof CSSStyleRule,
      ),
    );
    expect(rules.length).toBeGreaterThan(0);

    const matchingRules = rules.filter((rule) => {
      try {
        return clippingElement!.matches(rule.selectorText);
      } catch {
        return false;
      }
    });
    expect(matchingRules.length).toBeGreaterThan(0);

    const overflowRule = matchingRules.find((rule) => rule.style.overflow === "hidden");
    expect(overflowRule).toBeDefined();

    for (const rule of matchingRules) {
      const paddingTop = parseFloat(rule.style.paddingTop || "0");
      const paddingBottom = parseFloat(rule.style.paddingBottom || "0");
      expect(paddingTop).toBe(0);
      expect(paddingBottom).toBe(0);
    }
  });

  // Regression test for plan item 17-11: `.au-disclosure[data-open="true"]
  // .au-disclosure__content` (and the equivalent chevron rule) used descendant
  // combinators, so an open outer Disclosure's rule also matched a nested,
  // collapsed inner Disclosure's content and chevron - the inner section
  // could never collapse while its parent was open. Child combinators
  // (`> .au-disclosure__content`, `> .au-disclosure__trigger >
  // .au-disclosure__chevron`) scope each Disclosure to its own elements.
  //
  // jsdom does no layout, so this reuses the `document.styleSheets` plus
  // `Element.matches` technique from the 17-2 test above: it finds the
  // actual "open" declarations (the ones that flip `grid-template-rows` to
  // `1fr` and the chevron's `transform` to `rotate(45deg)`) and asserts
  // which live elements they match, rather than asserting on computed
  // pixels.
  it("keeps a nested Disclosure's content and chevron collapsed when the outer Disclosure is open", () => {
    render(
      <Disclosure title="CPU" open onToggle={() => {}}>
        <Disclosure title="Cores" open={false} onToggle={() => {}}>
          <p>Core 0</p>
        </Disclosure>
      </Disclosure>,
    );

    const outerTrigger = screen.getByRole("button", { name: "CPU" });
    const innerTrigger = screen.getByRole("button", { name: "Cores" });

    const outerContent = document.getElementById(outerTrigger.getAttribute("aria-controls") ?? "");
    const innerContent = document.getElementById(innerTrigger.getAttribute("aria-controls") ?? "");
    expect(outerContent).not.toBeNull();
    expect(innerContent).not.toBeNull();

    const outerChevron = outerTrigger.querySelector(".au-disclosure__chevron");
    const innerChevron = innerTrigger.querySelector(".au-disclosure__chevron");
    expect(outerChevron).not.toBeNull();
    expect(innerChevron).not.toBeNull();

    const rules = Array.from(document.styleSheets).flatMap((sheet) =>
      Array.from(sheet.cssRules).filter(
        (rule): rule is CSSStyleRule => rule instanceof CSSStyleRule,
      ),
    );
    expect(rules.length).toBeGreaterThan(0);

    const elementMatches = (element: Element, selector: string) => {
      try {
        return element.matches(selector);
      } catch {
        return false;
      }
    };

    const matchesOpenContentRule = (element: Element) =>
      rules.some(
        (rule) =>
          rule.style.gridTemplateRows === "1fr" && elementMatches(element, rule.selectorText),
      );
    const matchesOpenChevronRule = (element: Element) =>
      rules.some(
        (rule) =>
          rule.style.transform === "rotate(45deg)" && elementMatches(element, rule.selectorText),
      );

    // Sanity check: the outer, open Disclosure's own content and chevron
    // must still match the "open" rules.
    expect(matchesOpenContentRule(outerContent!)).toBe(true);
    expect(matchesOpenChevronRule(outerChevron!)).toBe(true);

    // The regression: the inner, closed Disclosure's content and chevron
    // must NOT match the outer's "open" rules.
    expect(matchesOpenContentRule(innerContent!)).toBe(false);
    expect(matchesOpenChevronRule(innerChevron!)).toBe(false);
  });
});
