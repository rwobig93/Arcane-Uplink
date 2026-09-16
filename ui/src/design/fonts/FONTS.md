# Bundled fonts - licence verification record

Per `temp/todo/1-4-design-system.md` step 2: every bundled font's licence is
verified against its own source (not assumed) before inclusion, and recorded
here. All three are **SIL Open Font License, Version 1.1 (OFL-1.1)**, which
is permissive/redistributable and compatible with this project's MIT
licence (OFL explicitly allows bundling, using and redistributing the font
software, including in commercial products, provided it is not sold
by itself and reserved font names aren't misused - none of that applies to
simply shipping these as webfonts here).

| Font           | Role                                                | Upstream source                                                                                 | Licence file copied here | Verified licence |
| -------------- | --------------------------------------------------- | ----------------------------------------------------------------------------------------------- | ------------------------ | ---------------- |
| Orbitron       | Display (headings, sigil/HUD labels)                | [google/fonts `ofl/orbitron`](https://github.com/google/fonts/tree/main/ofl/orbitron)           | `orbitron/OFL.txt`       | OFL-1.1          |
| Inter          | Readable UI text (body, labels, table cells)        | [google/fonts `ofl/inter`](https://github.com/google/fonts/tree/main/ofl/inter)                 | `inter/OFL.txt`          | OFL-1.1          |
| JetBrains Mono | Monospace (numeric readouts, IDs, code-like values) | [google/fonts `ofl/jetbrainsmono`](https://github.com/google/fonts/tree/main/ofl/jetbrainsmono) | `jetbrains-mono/OFL.txt` | OFL-1.1          |

Each `OFL.txt` in this directory is the exact, unmodified licence file
fetched from the font's own upstream directory in the `google/fonts`
repository (itself mirroring each font project's canonical OFL text) - not
copy-pasted from memory or a template.

## Subsetting

Upstream variable fonts (`Orbitron[wght].ttf`, `Inter[opsz,wght].ttf`,
`JetBrainsMono[wght].ttf`) were pinned to the static weights this design
system's typography tokens actually use (`fonttools varLib.instancer`),
then subset to Basic Latin + Latin-1 Supplement + common
punctuation/currency/symbol code points actually needed for the app's UI
text (`fonttools subset`), then compressed to WOFF2. The OFL permits this
kind of modification (subsetting/instancing) freely; it does not require
renaming since no font here claims to be an unmodified original
distribution and none of the Reserved Font Names are altered in a way the
licence restricts.

Weights shipped:

- Orbitron: 500, 700, 900
- Inter: 400, 500, 600, 700 (optical size pinned at 16)
- JetBrains Mono: 400, 500, 700

## Third-party notices

These records feed `scripts/generate-third-party-notices.mjs`
(`pnpm --dir ui run notices`), which regenerates
`ui/THIRD_PARTY_NOTICES` from this table plus each npm dependency's
installed licence metadata - re-run it whenever a font or dependency
changes.
