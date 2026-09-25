import { act, render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { ThemeProvider } from "../../theme/ThemeProvider";
import { themes } from "../../tokens/themes";
import { ToastProvider, useToast } from "./ToastProvider";

function DemoTrigger() {
  const { show } = useToast();
  return (
    <button type="button" onClick={() => show({ title: "Sync complete", message: "Done." })}>
      Show toast
    </button>
  );
}

// Regression test for plan item 14-1: ToastProvider is `createPortal(...,
// document.body)`, a sibling of ThemeProvider's `.au-theme-root` wrapper,
// not a descendant, so toast.css's `var(--au-color-*)` rules (the
// background/color/border on `.au-toast`) used to resolve to nothing - the
// same root cause as Modal/Tooltip, latent here since no toast style
// happened to depend on the vars strongly enough to be user-reported yet.
// jsdom does not resolve `var()` in `getComputedStyle` at all (see the
// `theme-contrast.test.tsx` note on unreliable computed-style CSS support),
// so this asserts on the same lower-level, still-real signal as the
// Modal/Tooltip tests: `document.documentElement.style` (what
// `ThemeProvider` now writes to for every portal in the document) actually
// carries the active theme's resolved value while a toast is shown.
describe("ToastProvider theming (portal scope)", () => {
  it("makes the active theme's colours resolvable at document.documentElement while a portalled toast is visible", async () => {
    render(
      <ThemeProvider defaultThemeId="arcane">
        <ToastProvider>
          <DemoTrigger />
        </ToastProvider>
      </ThemeProvider>,
    );

    await act(async () => {
      screen.getByRole("button", { name: "Show toast" }).click();
    });

    expect(document.querySelector(".au-toast-viewport")).not.toBeNull();
    expect(document.documentElement.style.getPropertyValue("--au-color-background-raised")).toBe(
      themes.arcane.colors.background.raised,
    );
    expect(document.documentElement.style.getPropertyValue("--au-color-text-primary")).toBe(
      themes.arcane.colors.text.primary,
    );
  });
});
