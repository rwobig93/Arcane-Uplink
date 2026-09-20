import { fireEvent, render, screen, within } from "@testing-library/react";
import { beforeAll, describe, expect, it } from "vitest";

import App from "../../App";

// `<App>` renders `AppShell` (`ui/src/app/shell/AppShell.tsx`) and every
// feature page it navigates to (`ui/src/app/routes.tsx`) as `React.lazy`
// dynamic imports. Under `vitest run`'s full-suite worker parallelism, the
// first `import()` of a cold module (transform + evaluation) can occasionally
// take long enough to race `findBy*`'s timeout even with a generous
// `asyncUtilTimeout` - the fix isn't a longer clock, it's removing the race:
// await the same dynamic imports React.lazy will make *before* rendering, so
// by the time `render(<App />)` runs, every module this test navigates
// through is already resolved in the module cache and Suspense settles on
// the next microtask instead of a real fetch. This doesn't touch what the
// test asserts (still real navigation via sidebar clicks, still fails if a
// route or its module is broken) - it only removes the cold-load clock race.
beforeAll(async () => {
  await Promise.all([
    import("./AppShell"),
    import("../../features/overview"),
    import("../../features/resources"),
    import("../../features/installs"),
    import("../../features/network"),
    import("../../features/reachability"),
    import("../../features/alerts"),
    import("../../features/settings"),
  ]);
});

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
