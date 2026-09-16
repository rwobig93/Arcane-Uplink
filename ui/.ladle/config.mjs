/**
 * Ladle catalogue config for the design system (`ui/src/design/`).
 *
 * Ladle chosen over Storybook per plan item 1-4 step 9: verified against
 * this project's React 19 + Vite 8 stack before adopting - `@ladle/react`
 * 5.1.1's own peer range (`react`/`react-dom` >=18) covers React 19, and
 * Ladle bundles its own internal Vite 6 toolchain for the catalogue dev
 * server/build (independent of - and installed alongside without conflict
 * with - this project's Vite 8 used by `vite build`/`tauri build`), so
 * there is no version collision between the two. The only peer-dependency
 * warning `pnpm install` surfaces is `react-inspector` (a props-inspector
 * addon panel, not core story rendering) declaring React <=18 in its own
 * `peerDependencies` - a soft warning, not a resolution failure, and does
 * not block the catalogue building/running (verified via `pnpm catalogue:build`).
 * Chosen over Storybook for faster cold-start/build given this item's
 * needs (documented component + theme-variant catalogue). Ladle's built-in
 * `a11y` addon panel (axe-core) is left enabled for live/manual inspection
 * while cataloguing; the CI-enforced accessibility gate for the
 * high-contrast theme is the standalone `vitest` + `axe-core` check in
 * `src/design/theme/theme-contrast.test.tsx` (see plan step 10 - either
 * approach is acceptable, this project uses both: Ladle's panel for
 * during-development feedback, vitest for a pass/fail CI gate).
 *
 * KNOWN ISSUE (verified 2026-09-13): `pnpm catalogue` (`ladle serve`, the
 * live dev server) currently fails to serve its client entry point in this
 * environment - `@vitejs/plugin-react@4.7.0` (Ladle's own isolated, nested
 * dependency) throws `Missing field \`moduleType\`` from its
 * `builtin:vite-react-refresh-wrapper` plugin. Root cause: this project's
 * own `vite@8.x` bundles Rolldown as its default build engine (`rolldown`
 * is a direct dependency of `vite@8`, not an opt-in alias), and Ladle's
 * bundled `@vitejs/plugin-react@4.7.0` appears to feature-detect a
 * Rolldown-powered Vite host and take an incompatible code path even
 * though Ladle's own nested `vite@6.4.3` is the plain esbuild/rollup
 * build (confirmed via each package's own `pnpm-lock.yaml` dependency
 * list - not a shared/hoisted single copy, a real cross-version
 * incompatibility). `pnpm catalogue:build` (`ladle build`) and
 * `pnpm catalogue:preview` (serving that static build) are both verified
 * working end-to-end (all 40 stories present in `meta.json`, assets serve
 * correctly) and are this project's reliable catalogue verification path
 * until Ladle ships a release compatible with Rolldown-based host
 * projects. Re-check `ladle serve` after any `@ladle/react` upgrade.
 */
export default {
  stories: "src/design/components/**/*.stories.tsx",
  addons: {
    a11y: { enabled: true },
  },
  outDir: "ladle-build",
};
