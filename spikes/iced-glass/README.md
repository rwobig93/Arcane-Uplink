# iced glass, chrome and renderer spike

Throwaway probe of the three window-level risks behind the Glass theme, the themed title bar and the renderer default (iced 0.14, window-vibrancy 0.8.1). Standalone workspace, not a member of the root workspace.

Measured on one machine: Windows 11 Pro 10.0.26200, software display adapter only (Microsoft Basic Render Driver / WARP, DX12, `device_type: Cpu`; Vulkan unusable - the loader lacks `VK_KHR_surface`). Anything that needs a real GPU, a visible compositor result or Linux is marked unverified.

## Run

```sh
cargo run --release --bin glass     # transparent undecorated window; Mica / Acrylic / Blur / Clear buttons
cargo run --release --bin chrome    # custom title bar, 8 resize grips, native-frame toggle
cargo run --release --bin probe     # prints adapter, backend, offered alpha modes, then exits
```

Scripted runs (print results and exit): `GLASS_AUTOTEST=1`, `CHROME_AUTOTEST=1`. `probe` keeps running with `PROBE_STAY=1`, animates with `PROBE_ANIMATE=1`, and requests an opaque window with `PROBE_OPAQUE=1`. `measure.ps1 [-Animate]` samples CPU for each backend selection (build `--release` first).

Renderer log lines (adapter, `Available alpha modes`, `Selected format`) are captured by `LogCapture` in `src/lib.rs`; iced has no public API for the surface alpha mode, so the log is the only source.

## Measurements (this machine)

| Check | Result |
| --- | --- |
| Default adapter | DX12, "Microsoft Basic Render Driver", `device_type: Cpu` |
| Surface alpha modes offered (wgpu DX12 on WARP) | `[Opaque]` only |
| Alpha mode iced reports selecting | `Auto` (iced only picks Pre/PostMultiplied when offered) |
| `apply_mica`, `apply_acrylic`, `apply_blur` + `clear_*` via `window::run` raw handle | all return `Ok` on Win11 |
| `WGPU_BACKEND=vulkan` | no usable Vulkan; iced falls back to tiny-skia |
| Idle CPU (static window, 12 s sample after 5 s warmup) | default 0.000 cores, vulkan(=tiny-skia) 0.000, dx12 0.000, tiny-skia 0.000 |
| Animating CPU (`window::frames()`, progress bar) | default/dx12 0.000 cores at about 30 fps (present-throttled; CPU of WARP threads not visible in the process time), vulkan(=tiny-skia) 1.17, tiny-skia 1.24 at about 600-640 fps |
| tiny-skia and transparency | window opens with `transparent: true`; softbuffer's Win32 backend (0.4.8) blits with `BI_BITFIELDS` and no alpha, so per-pixel transparency is not expected to work (source read, not visually verified) |

Notes:
- A static iced window is near zero CPU on every backend. The earlier spike figure (about 0.6 core on DX12/WARP) is an animation cost, not an idle cost.
- tiny-skia is not vsync-limited: an animating window renders at 600+ fps and burns more than one core. Production must cap the animation rate (for example a 30-60 fps timer subscription instead of `window::frames()`) whenever the backend is tiny-skia.
- Alpha mode `Opaque` only means a Mica/Acrylic/Blur backdrop cannot show through the client area even though the vibrancy calls succeed.

## Support matrix

| OS | GPU / adapter | Backend | Transparent surface | Mica | Acrylic | Blur | Result |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Windows 11 | software (WARP) | DX12 | alpha offered `[Opaque]` | calls Ok, not visible (opaque surface) | calls Ok, not visible | calls Ok, not visible | opaque fallback (measured modes; visual unverified) |
| Windows 11 | software (WARP) | tiny-skia | no per-pixel alpha (softbuffer source) | calls Ok, not visible | calls Ok, not visible | calls Ok, not visible | opaque fallback (source-derived; visual unverified) |
| Windows 11 | software (WARP) | Vulkan | n/a, no Vulkan | - | - | - | falls back to tiny-skia |
| Windows 11 | discrete/integrated GPU | DX12 / Vulkan | unverified (needs a real GPU; some drivers offer Opaque only) | unverified | unverified | unverified | decide at runtime with the rule below |
| Windows 10 | any | any | unverified | not supported by OS | unverified | unverified | decide at runtime; Mica unavailable |
| Linux X11 KDE | any | wgpu / tiny-skia | unverified | n/a | n/a | KDE only (`blur` setting) | unverified |
| Linux X11 GNOME | any | wgpu / tiny-skia | unverified | n/a | n/a | n/a | unverified, expect opaque fallback |
| Linux Wayland GNOME | any | wgpu / tiny-skia | unverified | n/a | n/a | n/a | unverified, expect opaque fallback |

## Fallback rule for production

Glass is the default theme. Use the real-glass styling (translucent panels over a window material) only when all of these hold; otherwise use the opaque glass styling (same deep-black neon palette, opaque panels):

1. the renderer is wgpu, not tiny-skia;
2. the selected adapter is not software (`device_type` Cpu, or the existing `DXGI_ADAPTER_FLAG_SOFTWARE` check in `crates/uplink-collectors/src/resources/windows/dxgi.rs`);
3. the surface offers a composite alpha mode other than `Opaque` (`PreMultiplied`, `PostMultiplied` or `Inherit`);
4. on Windows, the material call (`apply_mica`, else `apply_acrylic`, else `apply_blur`) returned `Ok`; on Linux, only KDE X11/Wayland with `blur: true`.

Because iced exposes none of conditions 2 and 3 through a public API, production code needs to read them itself: create a throwaway wgpu surface/adapter query at startup (`surface.get_capabilities(&adapter).alpha_modes`), or parse the iced_wgpu info logs as this spike does. Window creation must set `transparent` from the same decision, because it cannot be changed later.

## Frameless chrome

Verified by `CHROME_AUTOTEST=1` on Windows (numbers, not visuals):

| Step | Inner size |
| --- | --- |
| start, undecorated | 900x560 |
| after `toggle_decorations` (native frame) | 884x521 |
| after second `toggle_decorations` | 900x560 |
| `toggle_maximize` then `is_maximized` | true, 1488x1169 |
| `show_system_menu` | task completes without error |

- Runtime `toggle_decorations` is reliable on Windows: it round-trips and the window is not re-created. The outer size is kept, so the client area changes by the frame size (16x39 here) and the layout must tolerate that resize. There is no `set_decorations`, so the app must track the current mode itself (initial state from the window settings, then flip on each toggle). Recreating the main window is not needed for a title bar mode change on Windows. Linux is unverified.
- Custom bar: drag (`window::drag`), eight edge/corner grips (`window::drag_resize` with a `mouse_area` interaction cursor), minimise, maximise, close, double-click maximise and right-click `show_system_menu` are implemented in `chrome`. Whether the drag and resize gestures feel right needs interactive testing; they could not be exercised by the scripted run.
- Windows snap layouts (maximise-button flyout) and Aero snap behaviour of an undecorated window were not checked.

## Unverified here

- Any visual outcome of Mica, Acrylic and Blur (software adapter, no observable glass).
- Real GPU alpha modes on NVIDIA/AMD/Intel, DX12 and Vulkan.
- Windows 10 behaviour; Acrylic resize lag.
- All Linux cases (X11 KDE, X11 GNOME, Wayland GNOME).
- Interactive drag/resize grips and the maximise-button snap flyout.
