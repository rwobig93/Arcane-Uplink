# iced UI spike

Throwaway evaluation of moving the Tauri 2 + React UI (`ui/`) to [iced](https://iced.rs) 0.14. Standalone workspace, not a member of the root workspace. All data is mock.

## Run

From this directory:

```sh
cargo run --release --bin main_menu    # app shell: animated sidebar, live Overview tiles
cargo run --release --bin settings     # tabbed settings with real control types, confirm modal
cargo run --release --bin widget_full  # borderless 360x480 "full" desktop widget
```

Every binary has the accent switcher (Cyan, Magenta, Lime, Amber, Violet); changing it cross-fades the whole palette over 350 ms. `widget_full` is draggable by its title row and has a Pin button (always-on-bottom toggle) and a close button.

## Layout

- `src/palette.rs` - `NeonPalette` (semantic roles borrowed from `ui/src/design/tokens/themes.ts`), `Preset`, `to_theme()`
- `src/style.rs` - style closures as methods on the palette (buttons, panels, text input, toggler, slider, progress bar, pick list, menu)
- `src/anim.rs` - `Tween` (eased scalar, retargets from its current value), `pulse`
- `src/switcher.rs` - `ThemeState`: active preset, palette cross-fade, reusable swatch row
- `src/widgets.rs` - `Sparkline` (canvas), `Tile`, `live_dot`
- `src/mock.rs` - xorshift random-walk generator for CPU, memory, GPU, disk, network and latency
- `src/bin/*.rs` - the three binaries

## Animation and idle CPU

iced redraws only on events, so animation is driven by subscriptions that exist only while needed:

- `window::frames()` is subscribed only while a `Tween` or the palette cross-fade is in flight
- live screens (Overview, Resources, Network, the widget) add a 15 Hz pulse tick for the live dot and a 1 Hz sample tick
- static screens (settings, the other sections) subscribe to nothing when idle, so they schedule no redraws

## Findings

Mapped cleanly from React:

- Elm-style `State` / `Message` / `update` / `view` replaces component state and reducers; the typed message enum made the settings screen straightforward
- Semantic theme tokens map one-to-one onto a `Theme::custom` palette plus per-widget style closures, and the closures can take a mid-transition palette so theme cross-fades come for free
- Layout (`row`, `column`, `container`, `stack`, `Fill` / `FillPortion`) covers the flex layouts used here
- Toggles, sliders, pick lists, text inputs and progress bars are built in and fully stylable (borders, shadows), including the glow-style halo
- `canvas` was enough for a filled-area sparkline with a sliding window; no charting crate needed
- Modal confirm is `stack` + `opaque` + `mouse_area` scrim

Harder or missing in 0.14:

- No built-in continuous hover or selection transitions: widget styles only receive a discrete `Status`, so animated hover needs per-item `Tween` state plus `mouse_area` enter/exit events, and the sliding nav indicator is hand-built from a `stack` and a computed spacer
- Animation is manual (own `Tween` plus the frame subscription); iced has an `Animation` type but it is aimed at simple toggles, not palette interpolation
- Charts: only primitive `canvas` drawing; axes, tooltips, zoom and the uPlot/deck.gl/maplibre features used by the real app (Resources, Network map) would each need custom work or a crate
- Text: no rich text editing or selection across widgets, so copy-friendly text (tokens, logs) needs `text_input` or `text_editor`
- Transparent and always-on-bottom windows are exposed as `window::Settings` (`transparent`, `decorations`, `level`) and `window::set_level`; the runtime Pin toggle compiles and the window launches, but desktop-layer behaviour (WorkerW embedding, click-through, per-monitor DPI) was not verified
- Accessibility: unverified, iced 0.14 has no screen-reader integration that was checked here
- Tray icon, autostart, updater and IPC to the agent are not part of iced and would stay in Rust crates (`tray-icon`, existing agent client)
- No equivalent of the React app's WebGL ambient effects layer; it would need `shader` widget work

Measured on this machine (Windows 11, release build):

- release binaries: main_menu 11.3 MB, settings 11.3 MB, widget_full 11.3 MB (thin LTO, stripped); each launches and stays alive
- working set after 6 s: main_menu 76 MB, settings 52 MB, widget_full 58 MB
- idle CPU is dominated by the renderer, not the app: this machine only exposes a software display adapter, and with the default wgpu backend (DX12 resolving to software) main_menu on Overview used about 0.6 core, while `WGPU_BACKEND=vulkan` used about 0.05 core and `ICED_BACKEND=tiny-skia` about 0.035 core; on real GPU hardware the numbers are unverified
- with the default backend `settings` (no subscriptions at idle) used 0 CPU seconds over 10 s and `widget_full` (1 Hz data, frames about 65 percent of the time) used about 0.09 core
- visual quality of the windows was not inspected by screenshot; only launch and liveness were checked
