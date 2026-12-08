# Library gotchas

Hard-won facts about third-party libraries this repo uses, confirmed against the installed versions this session (not from memory). One or two lines each: the trap, then the correct usage.

## Windows GPU/perf counters
- `\GPU Process Memory(*)\Dedicated Usage` is per-process; summing across processes over-reports (Microsoft docs it inflating and never correcting after a process frees GPU resources, KB4490156). Use `\GPU Adapter Memory(*)\Dedicated Usage` for an adapter-wide figure - matches Task Manager.
- DXGI `QueryVideoMemoryInfo` reports the CALLING PROCESS's video memory usage, not the adapter's total - wrong API for "how much VRAM is in use system-wide". Use only for adapter identity/capacity.
- Every adapter's PDH instance reports as `phys_0`, so keying adapters on that index merges distinct GPUs (a discrete card and the Microsoft Basic Render Driver were being summed). Key on the DXGI LUID and drop `DXGI_ADAPTER_FLAG_SOFTWARE` adapters.
- `PDH_INVALID_DATA` on a counter with no data yet is routine on the first tick and whenever an instance appears mid-window. Treating any non-success status as a hard error fails the whole tick.

## trippy-core (Windows)
- On Windows, trippy-core receives replies on a raw ICMP socket, which Windows Defender Firewall silently drops unless an inbound ICMP (echo-reply, time-exceeded) allow rule exists - every probe reads as 100% loss while `ping.exe` works. ICMP ping/trace use `IcmpSendEcho2` instead (`reachability/windows/privileged.rs`); TCP/UDP traces through trippy still need the firewall rule (20-9, https://trippy.rs/guides/windows_firewall/).

## systemd / dpkg / rpm packaging
- `systemctl try-restart` is documented as a no-op on an INACTIVE unit, so it cannot resurrect a service something already stopped. deb order on upgrade is old `prerm` -> unpack -> new `postinst configure`, so a `try-restart` in `postinst` only works if `prerm` stops the unit ONLY on `remove` (that is what `dh_installsystemd` generates at compat 10+; dpkg replaces files by `rename(2)`, so a running process safely keeps its old inode). rpm order on upgrade, verified with `rpm -Uvv` on a real 1.0.0 -> 2.0.0 upgrade, is new `%post` -> old `%preun` -> old `%postun`, so a restart in `%post` gets undone by the old `%preun`; the restart belongs in `%postun` behind `[ "$1" -ge 1 ]` (`%systemd_postun_with_restart`'s slot) and `%preun` should stop only when `$1 = 0`.

- journald `MESSAGE_ID` `be02cf6855d2428ba40df7e9d022f03d` is the start-JOB failure (`JOB_RESULT`), not the unit failure; "Unit failed" with `UNIT_RESULT` is `d9b373ed55a64feb8242e02dbe79a49c` (checked in `journalctl --list-catalog`, systemd 262). `--list-boots -o json` prints `[{index,boot_id,first_entry,last_entry}]` on systemd 262; older versions may ignore `-o` and print only the table (parser also accepts an em dash between the times, unverified). `-n` does not override `--after-cursor` (newest cursor + `-n 3` prints nothing).

## Docker systemd test containers
- `debian:*` and `ubuntu:*` images ship NO `/sbin/init` (verified: `docker run --rm debian:13 ls /sbin/init` -> No such file), so a harness that exec's it as PID 1 can never boot. Also, `set -o pipefail` combined with `docker exec ... | grep -q` kills `docker exec` with SIGPIPE (exit 141), so readiness probes silently never succeed. On Git Bash, `MSYS_NO_PATHCONV` must be exported at FILE scope - setting it inside a function invoked via `$(...)` does not prevent docker path rewriting.

## git line endings
- With `core.autocrlf=true` and index blobs already LF, `git status` can report ~1000 entries that are STAT-dirty only, not content changes - `git diff --name-only` (content-level) is the real number, and `git update-index --refresh` clears the noise non-destructively.

## iced 0.14 (`iced`, `iced_wgpu`, `iced_tiny_skia`)
- Plain iced buttons are not Tab-focusable: use `kit/focus_button.rs` (`focus_button`) for any button that must take keyboard focus; text inputs and the combobox are focusable on their own. Other keyboard handling is owned by the screens via `iced::event::listen_with` (see `crates/uplink-app/examples/kit_gallery.rs`).
- On this VM `Instant::now()` costs microseconds per call, so per-point clock reads in hot paths add up; iced 0.14 rebuilds and redraws every window after every app message.
- iced 0.14 `combo_box` does not forward `operate`, so `focus_next`/`focus_previous` skip its text input; `kit/combobox.rs` wraps it (`TabStop`) to report the focus state and leaves Tab unhandled (combo_box otherwise spends Tab on its menu and traps focus). Focus moves never scroll: `kit/focus_reveal.rs` scrolls the `MODAL_BODY` scrollable after `FocusMove`.
- No accessibility tree or screen reader support (accepted).
- tiny-skia is not vsync-limited: an animating window renders 600+ fps and burns more than a core. Cap animation frame rate whenever the backend is tiny-skia (the effects scenes self-schedule at tier rates for this reason).
- iced exposes neither the adapter type nor the surface alpha modes publicly. Real glass needs a wgpu renderer, a non-software adapter, a non-`Opaque` alpha mode and a successful vibrancy call; window `transparent` must follow the same decision at creation because it cannot change later. The renderer log lines are the only source of the alpha mode. Use real glass only when the renderer is wgpu, the adapter is not software, the surface offers a non-`Opaque` alpha mode and (Windows) `apply_mica`/`apply_acrylic`/`apply_blur` returned `Ok` (Linux: only KDE with `blur: true`); otherwise use the opaque glass styling.
- tiny-skia glow shadows leave halo boxes where a hovered or selected element used to be: iced's damage tracking ignores shadow extents.
- `Animated::is_animating` over-reports when start == target; use `kit::chart::is_moving` to decide whether a frame is needed.
- `toggle_decorations` works on Windows without recreating the window, so the app tracks title-bar mode itself; OS-initiated maximise (Win+Up) is not reflected in the custom title bar icon.
- Chart time labels are UTC until a local offset source exists (`ChartState::with_time_axis(TimeAxis::new(offset))`).
- `DesktopLayer::attach/detach(RawWindowHandle)` must run on the window's own thread; on Wayland the on-desktop widget mode is unavailable.

## wgpu / cargo
- If `wgpu-hal` fails to compile with E0308/E0277, pin `gpu-allocator`: `cargo update -p gpu-allocator --precise 0.27.0`. Never run a bare `cargo update`.
- `tray-icon` 0.27 needs the `ksni` feature for a Linux tray (StatusNotifierItem); without it the Linux tray reports unavailable and close-to-tray is vetoed.

## Windows thermal zones
- `\Thermal Zone Information(*)\Temperature` is whole Kelvin; a real zone can hold one value for 12+ s, so zones latch as trusted after they first vary (`ZoneTracker`). `High Precision Temperature` is read when present and its unit is picked by magnitude (>= 1000 is tenths of Kelvin). The on-machine unit/flicker diagnostic (item 28-4 step 1) is still unrecorded; add its outcome here once run on physical hardware.

## Windows D3DKMT adapter perf data
- `windows` 0.62.2 exposes `D3DKMTOpenAdapterFromLuid`, `D3DKMTQueryAdapterInfo(KMTQAITYPE_ADAPTERPERFDATA)` and `D3DKMT_ADAPTER_PERFDATA` under the `Wdk_Graphics_Direct3D` feature (not `Win32_*`); the handle is a plain `u32` closed with `D3DKMTCloseAdapter`. `Temperature` is deci-Celsius and 0 means the driver reports none. Whether the open succeeds from the LocalSystem service session is unverified; the source disables itself when every adapter is refused.
