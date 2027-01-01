# Library gotchas

Hard-won facts about third-party libraries this repo uses, confirmed against the installed versions this session (not from memory). One or two lines each: the trap, then the correct usage.

## Windows GPU/perf counters
- `\GPU Process Memory(*)\Dedicated Usage` is per-process; summing across processes over-reports (Microsoft docs it inflating and never correcting after a process frees GPU resources, KB4490156). Use `\GPU Adapter Memory(*)\Dedicated Usage` for an adapter-wide figure - matches Task Manager.
- DXGI `QueryVideoMemoryInfo` reports the CALLING PROCESS's video memory usage, not the adapter's total - wrong API for "how much VRAM is in use system-wide". Use only for adapter identity/capacity.
- Every adapter's PDH instance reports as `phys_0`, so keying adapters on that index merges distinct GPUs (a discrete card and the Microsoft Basic Render Driver were being summed). Key on the DXGI LUID and drop `DXGI_ADAPTER_FLAG_SOFTWARE` adapters.
- `PDH_INVALID_DATA` on a counter with no data yet is routine on the first tick and whenever an instance appears mid-window. Treating any non-success status as a hard error fails the whole tick.
- `PdhAddCounterW` needs counter paths in the display language (a de-DE install fails English constants with `PDH_CSTATUS_NO_OBJECT`); use `PdhAddEnglishCounterW`. Verified 2026-12 on this host: it accepts `(*)` wildcard paths (`\LogicalDisk(*)\% Idle Time`, `\GPU Adapter Memory(*)\Dedicated Usage`, `\Processor Information(*)\% Processor Performance`) and `PdhGetFormattedCounterArrayW` then returns one `(instance, value)` item per instance (`C:`, `HarddiskVolume4`, `_Total`; `0,0`... for processor groups). Microsoft's note says the non-wildcard parts are localised while the wildcard stays unexpanded, so this should hold on other languages; not run on a non-English install. The size probe (null buffer, size 0) returns `PDH_MORE_DATA` with the byte size; a counter set with no instances returns `PDH_NO_DATA` (`\Thermal Zone Information(*)` on this PC).
- PowerShell passes `$null` to a P/Invoke `string` parameter as an empty string; use `[NullString]::Value` for a null `szDataSource`.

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
- iced_wgpu 0.14.0 reuses the first surface's composite alpha mode for every later window; on X11 (XWayland too) with Vulkan an opaque window after a transparent one panics in `Surface::configure`. Create widget and popup windows with the main window's `transparent` flag there (`SecondaryTransparency`).
- iced_winit 0.14.1 `update` polls a new task at once with a no-op waker and queues ready messages without waking the event loop; only the redraw it requests from each open window does. With no window open, or on Wayland only covered or minimised ones (KWin sends them no frame callback and winit skips the wake while a redraw is pending; measured 25-46 s), they sit until an unrelated event, so `App::update` makes the outermost task pending on its first poll (`run_through_the_event_loop`), which sends it through the runtime and the event loop proxy. `Task::done` alone is not enough: `Task::batch` polls a woken child again in the same poll when a sibling finishes, which absorbs its yield. Boot tasks always go through the runtime.
- winit cannot create a hidden window on Wayland (iced presents its first frame, which maps it). On native Wayland a hidden start opens no main window (`HideStrategy::creates_hidden_window`), so `App::main` may name no window: check `App::windows` before relying on it.
- winit 0.30 cannot raise or restore an open window on Wayland (`focus_window` is empty, `set_minimized(false)` is ignored). `platform/wayland_activation.rs` sends `xdg_activation_v1.activate` over winit's connection through `Backend::from_foreign_display`, which makes its own event queue. Create and drop everything inside one `window::run` call: a cached proxy or queue would outlive the display. Reading the socket there also fills winit's queue, which its next `prepare_read` notices. A wrong token is not reported; KWin then only marks the window as demanding attention.
- iced reports the focus on Wayland from `wl_keyboard` enter/leave, so a seat without a keyboard never reports it.
- tiny-skia glow shadows leave halo boxes where a hovered or selected element used to be: iced's damage tracking ignores shadow extents.
- `Animated::is_animating` over-reports when start == target; use `kit::chart::is_moving` to decide whether a frame is needed.
- `Subscription::map` folds the mapper's `TypeId` into the recipe hash, so the same `window::frames()` mapped by two different closures or variants runs as two streams. The shell owns the only frame stream (`App::wants_frames` ORs theme, sidebar, toasts and `Features::wants_frames`); screens expose `wants_frames` and never call `motion::frames` themselves.
- `toggle_decorations` works on Windows without recreating the window, so the app tracks title-bar mode itself; OS-initiated maximise (Win+Up) is not reflected in the custom title bar icon.
- Chart time labels are UTC until a local offset source exists (`ChartState::with_time_axis(TimeAxis::new(offset))`).
- `DesktopLayer::attach/detach(RawWindowHandle)` must run on the window's own thread; on Wayland the on-desktop widget mode is unavailable.
- One pending redraw time per window: `RedrawRequest::At` replaces the slot (`iced_winit-0.14.1/src/window.rs:205`), so `iced::widget::tooltip` arming `request_redraw_at(now + delay)` from a mouse event pushes back an animation's sooner frame request (the effects scene stalled for the 450 ms tooltip delay). Wake early from mouse events and schedule later wakes from redraw events; `kit/hover_label.rs` does this and `kit::tooltip::Tooltip` is built on it. Avoid `iced::widget::tooltip`; callers without a palette use `HoverLabel::styled`.
- iced_winit 0.14.1 with an app scale factor: `window::size`, `resize`, `Resized` and `monitor_size` are in content units (system x app scale), `position`, `move_to` and `scale_factor` use the system scale only, but `Moved` is divided by both. `min_size` at creation ignores the app scale, `set_min_size` applies it once in physical pixels, `Position::Centered` centres the unscaled size, and a scale change at runtime sends no `Resized`.
- A paced canvas whose cache key holds `clock.now()` rebuilds every frame; while a continuous scroll is the only motion, key it on a quantised pixel offset (`SparkKey.scroll_step`, `SCROLL_STEP` in `kit/sparkline.rs`).

## wgpu / cargo
- If `wgpu-hal` fails to compile with E0308/E0277, pin `gpu-allocator`: `cargo update -p gpu-allocator --precise 0.27.0`. Never run a bare `cargo update`.
- The Linux tray is `ksni` 0.4 directly (`platform/tray/sni.rs`); `tray-icon` is a Windows-only dependency. `ksni::blocking` runs on one static current-thread tokio runtime, which may be entered under iced's runtime guard but not inside a task. Its `spawn` and `Handle::update` wait for the tray host's D-Bus replies with no time limit, so they are only called from the `tray` thread, never from the UI thread. Release builds use `panic = "abort"`, so a panic on a tray thread ends the app.
- `ksni` 0.4 passes the activation token to the click and menu callbacks as `Option<String>`. It waits up to 20 ms for one before the callback, without holding its state, so a token sent just after the click still arrives; it drops tokens older than 1 s. Plasma 6 sends `ProvideXdgActivationToken` before `Activate` on the same connection.
- `keyring` 4 pulls zbus 5 into the lock through its Linux secret-service store even when only Windows uses it, and cargo-deny follows that edge. The agent uses the Windows credential store crate directly instead (`crates/uplink-agent/src/alerts/secrets.rs`); adding `keyring` back brings the zbus 5 advisories back.
- A desktop sends a notification's `ActivationToken` signal only to the connection that called `Notify`, before `ActionInvoked` (spec; GNOME Shell unicasts all three signals). `notify-rust` 4.19 ignores the signal and keeps its connection private, so `platform/notifications/linux.rs` speaks to the server on its own `zbus` connection, with one match rule for all signals to keep their order.

## Windows thermal zones
- `\Thermal Zone Information(*)\Temperature` is whole Kelvin; a real zone can hold one value for 12+ s, so zones latch as trusted after they first vary (`ZoneTracker`). `High Precision Temperature` is read when present and its unit is picked by magnitude (>= 1000 is tenths of Kelvin). The on-machine unit/flicker diagnostic (item 28-4 step 1) is still unrecorded; add its outcome here once run on physical hardware.

## Windows D3DKMT adapter perf data
- `windows` 0.62.2 exposes `D3DKMTOpenAdapterFromLuid`, `D3DKMTQueryAdapterInfo(KMTQAITYPE_ADAPTERPERFDATA)` and `D3DKMT_ADAPTER_PERFDATA` under the `Wdk_Graphics_Direct3D` feature (not `Win32_*`); the handle is a plain `u32` closed with `D3DKMTCloseAdapter`. `Temperature` is deci-Celsius and 0 means the driver reports none. Whether the open succeeds from the LocalSystem service session is unverified; the source disables itself when every adapter is refused.

## PawnIO (CPU package temperature, `crates/uplink-collectors/src/resources/windows/cpu_die_temp.rs`)

- PawnIOLib was folded into the main repo (`namazso/PawnIOLib` README: "Moved to the main PawnIO repository"). Read `PawnIO/include/pawnio_um.h` and `PawnIOLib/PawnIOLib.cpp` there.
- Device: `\Device\PawnIO` (NT path, opened by PawnIOLib with `NtOpenFile`, GENERIC_READ|GENERIC_WRITE). From Win32 use `\\?\GLOBALROOT\Device\PawnIO`. `\DosDevices\PawnIO` (`\\.\PawnIO`) is "DEPRECATED", absent in 2.1.0 and restored in 2.2.0 only for broken third-party libs - do not rely on it.
- IOCTLs: `CTL_CODE(41394, fn, METHOD_BUFFERED, FILE_ANY_ACCESS)` with fn 0x821 LOAD_BINARY, 0x841 EXECUTE_FN, 0x861 VERSION (= 0xA1B22084 / 0xA1B22104 / 0xA1B22184). Identical in 2.1.0 and 2.2.0.
- One module per handle: LOAD_BINARY on a handle that already has one fails `STATUS_ALREADY_INITIALIZED`; the module is destroyed on handle close.
- EXECUTE_FN input = function name zero-padded to 32 bytes, then u64 cells; output = u64 cells. Names must be < 32 bytes. VERSION output must be exactly 4 bytes: `major<<16 | minor<<8 | patch`.
- Module blob layout: `u32 sig_len` + signature + AMX. Release blobs have sig_len 512 (RSA-4096). Signature check is in `vm.cpp` against a compiled-in namazso 2023 key; `PAWNIO_UNRESTRICTED` builds ignore the result.
- Module functions (PawnIO.Modules 0.2.12): `IntelMSR.bin` `ioctl_read_msr` (1 in, 1 out; allow-list includes 0x1A2 and 0x1B1), `AMDFamily17.bin` `ioctl_read_smn` (1 in, 1 out; writes the address to PCI 0:0:0 offset 0x60, reads 0x64). `main` rejects other vendors and AMD families outside 17h-1Ah, so the load fails there.
- `msr_read` runs on whatever CPU the calling thread is on; fine for package-scope MSRs on single-socket desktops.
- Detection: service key `HKLM\SYSTEM\CurrentControlSet\Services\PawnIO` (INF `AddService = PawnIO`, demand start, SoftwareDevice class). winget `ProductCode: PawnIO`, Apps entry DisplayName `PawnIO`, Publisher `namazso`.
- Editions: the "Unrestricted" edition is test-signed and loads only with BCD test signing; there is no cheap user-mode edition query, so the agent refuses whenever `SystemCodeIntegrityInformation` shows TESTSIGN or DEBUGMODE (or CI off).
- Installer: `PawnIO_setup.exe`, 2.2.0 SHA-256 `1f519a22e47187f70a1379a48ca604981c4fcf694f4e65b734aaa74a9fba3032` (GitHub asset digest, winget manifest and a local hash agree). Silent switch `-install -silent` and success codes 0/3010 come from the winget manifest and the Chocolatey package, not upstream docs. Same exe for x64 and arm64.
- Modules zip 0.2.12 SHA-256 `09698897ce19b92f1043a2e322cfcf0b1fe823e0b576971b178a65244fb0af9d`; `IntelMSR.bin` `30a5a302...ce12`, `AMDFamily17.bin` `dae74615...7a91` (full digests in `cpu_die_temp.rs` and `scripts/ci/Build-Windows.ps1`, keep both in sync).
- Intel decode: Linux coretemp now masks the readout with 0xFF (bits 23:16, recent CPUs) and honours the bit 31 valid flag for package status too.
- AMD decode (Linux k10temp): `(reg >> 21) * 0.125`, minus 49 when bit 19 or both bits 17:16 are set; Tdie offsets only for Ryzen 1600X/1700X/1800X (20), 2700X (10), Threadripper 19xx/29xx (27).
- Load model (`PawnIO.inf.in`, `pawnio_um.h`, verified 2026-12-11): `Root\PawnIO` is a root-enumerated `SoftwareDevice`, kernel driver `StartType 3` (demand). The driver loads only when that device node exists and is enabled; PawnIOLib never starts the service, so `\Device\PawnIO` does not exist until something starts it. `sc query PawnIO` on a reporting PC (driver 2.2.0, installed by another tool): `STOPPED`, `WIN32_EXIT_CODE 1077` (`ERROR_SERVICE_NEVER_STARTED`) - the collector's open fails with file-not-found and the agent reports `driver_not_running=1077`. `AMDFamily17.p` accepts families 0x17-0x1A, so Zen 5 (1Ah) is supported.
- Version load models (from `driver.cpp` at tags 2.0.0, 2.1.0, 2.2.0): 2.0.0 is a legacy system-start driver with its own class; 2.1.0 is a DriverStore driver whose `DriverEntry` creates `\Device\PawnIO` with `IoCreateDeviceSecure`; 2.2.0 creates the device only in `AddDevice` for the `Root\PawnIO` node (`DriverEntry` creates nothing). The installer's uninstaller removes only the virtual device and leaves the driver package (`namazso/PawnIO.Setup` issue 5), so a PC another tool "uninstalled" PawnIO from keeps the `PawnIO` service key with no device node: starting the service loads the driver (service reads RUNNING) but `\Device\PawnIO` never appears and the open fails with file-not-found. `pawnio_diagnosis.rs` tells these apart (service key, SCM state and exit codes, driver file version of the service `ImagePath`, `CM_Get_Device_ID_ListW` with `CM_GETIDLIST_FILTER_SERVICE` plus `CM_Locate_DevNodeW`/`CM_Get_DevNode_Status`, Memory integrity bit) and the app offers one remedy per cause. UNVERIFIED on hardware: that the filtered ID list includes non-present nodes, that LocalSystem can read the DriverStore `ImagePath` file version, and the manual removal/disable/re-enable sequence (`pnputil /remove-device`, `/disable-device`, then Device Manager) - record results here after running them on a Windows 11 PC with PawnIO 2.2.0.
- `pnputil /enable-device` and `/restart-device` exist from Windows 10 2004; Microsoft Learn ("PnPUtil Command Syntax") documents no exit codes, so the app treats 0 as success, 3010 as restart needed and anything else as a failure shown with its code.
- Start / repair: "Start PawnIO" runs `%SystemRoot%\System32\sc.exe start PawnIO` elevated. Whether `PawnIO_setup.exe -install -silent` repairs an existing install (recreates a missing or disabled root device) is UNVERIFIED: the installer source is not public (`namazso/PawnIO.Setup` hosts releases only; the 2.2.0 notes say it upgrades over 2.1.0 without an uninstall), so Repair just reruns it.
- `SYSTEM_CODEINTEGRITY_INFORMATION.CodeIntegrityOptions` bits: ENABLED 0x1, TESTSIGN 0x2, UMCI_ENABLED 0x4, UMCI_AUDITMODE 0x8, TEST_BUILD 0x20, PREPRODUCTION_BUILD 0x40, DEBUGMODE_ENABLED 0x80, FLIGHT_BUILD 0x100, FLIGHTING_ENABLED 0x200, HVCI_KMCI_ENABLED 0x400, HVCI_KMCI_AUDITMODE 0x800, HVCI_KMCI_STRICTMODE 0x1000, HVCI_IUM_ENABLED 0x2000. Memory integrity (HVCI) adds the HVCI bits on top of ENABLED, so `kernel_signing_enforced` (ENABLED set, TESTSIGN and DEBUGMODE clear) reads it correctly; only ENABLED, TESTSIGN and DEBUGMODE matter. Not yet read on a machine with Memory integrity on.
- Coordination: LibreHardwareMonitor and others wrap PCI index/data accesses in the named mutex `Global\Access_PCI` (created with a World full-control ACL). Creating global objects needs SeCreateGlobalPrivilege, so standard users cannot squat it.

## NSIS (`packaging/windows/installer.nsi`)

- `${GetOptions} $CMDLINE "/P"` is a prefix match (FileFunc `GetOptionsBody`): any new switch starting with an existing one (`/P`, `/R`, `/NS`, `/UPDATE`, `/S`) is misread. That is why the PawnIO switch is `/CPUTEMP=1`, not `/CPUTEMP=1`.
- `$%VAR%` expands an environment variable at compile time, and `!if ! /FileExists "..."` + `!error` makes makensis fail when a staged payload is missing (checked with makensis from `%LOCALAPPDATA%\.cargo-packager\NSIS`).

## Event Viewer deep link (`uplink-host/src/shell_actions/event_viewer.rs`)

- `eventvwr.exe` and `mmc.exe eventvwr.msc` both need elevation: `CreateProcess` (Rust `Command`, .NET `Process.Start` without shell) fails with error 740, so the launch goes through `ShellExecuteW "open"` (UAC prompt). The view-file result was not observed (UAC cannot be approved from an agent session); `wevtutil qe Application "/q:*[System[(EventRecordID=N)]]"` and the `TimeCreated[@SystemTime>=... and <=...]` XPath both select the event, so the record-id view is primary and `EventViewerTarget::with_time_window` is the fallback if a live check shows the view file ignores the predicate.

## Per-process usage sources

- Windows `NtQuerySystemInformation(SystemProcessInformation)` entry (x64, `resources/windows/process_table.rs`): `NextEntryOffset` 0, `CreateTime` 32, `UserTime` 40, `KernelTime` 48 (all 100 ns, FILETIME epoch), `ImageName` UNICODE_STRING 56 (its buffer pointer is an absolute address inside the same buffer), `UniqueProcessId` 80, `WorkingSetSize` 144, `ReadTransferCount` 232, `WriteTransferCount` 240, fixed size 256, thread records follow. These sit inside the `windows` crate's `Reserved1` (8..56) and `Reserved7` (208..256); compile-time asserts pin the array offsets and tests compare `CreateTime`, CPU time and I/O growth against `GetProcessTimes` / a file write on a live host (verified 2026-12-13). Transfer counts are file, network and device bytes, so the scope is `AllIo`. PID 0 is the idle process: idle time, not usage.
- Linux taskstats (`resources/linux/taskstats.rs`): query `TASKSTATS_CMD_ATTR_TGID` (not `PID`, which returns only the leader thread) after resolving the family id with `CTRL_CMD_GETFAMILY`. `struct taskstats` offsets from `linux/taskstats.h`: `version` 0, `read_bytes` 248, `write_bytes` 256; I/O fields exist from version 4. The command needs `CAP_NET_ADMIN` and the initial user and PID namespaces, so containers fall back to `/proc/<pid>/io`. Not yet verified under the packaged unit's sandbox on a systemd host.

## aya-ebpf 0.2.1 / bpfel-unknown-none (`crates/uplink-ebpf`)
- `bpfel-unknown-none` (nightly-2026-11-25) exposes no `core::sync::atomic::AtomicU64`; use `core::intrinsics::atomic_xadd::<u64, u64, { AtomicOrdering::Relaxed }>` with the result unused. Relaxed + unused compiles to `lock *(u64 *)` (`BPF_XADD`, imm 0), accepted before 5.12; check with `llvm-objdump -d` that no `atomic_fetch_add` appears.
- fexit `ctx.arg(n)` for an `int` return: the 64-bit slot is not sign-extended, so read it as `i32` (as `i64`, `-EAGAIN` becomes 2^32 - 11). Verified on WSL2 6.18.
- Shared (non-per-CPU) map values are copied to userspace with plain `memcpy`, so a single u64 can in principle tear under concurrent atomic adds; per-CPU maps use `bpf_long_memcpy`. Not observed in the live suite.

## GitHub REST API
- GitHub GET `/releases/tags/{tag}` returns published releases only; find drafts in GET `/releases` (push access). `make_latest` is a string enum (`"true"`/`"false"`/`"legacy"`). Asset `digest` is `sha256:<hex>` or null.

## Git Bash and fake tooling
- Git Bash: arguments passed to a native Windows python are path-converted inconsistently (`--data-binary @/tmp/x` converted, `--header @/tmp/x` not); fakes must translate /tmp paths themselves.

## wiremock
- `MockServer` is pooled, so dropping it does not close the port; use a dead address such as `127.0.0.1:9` for a refused connection.

## ferrisetw (Windows ETW)
- ferrisetw 1.2 `try_parse::<uN>` checks only byte length and uses native-endian reads; `try_parse::<IpAddr>` requires an IPv4/IPv6 out-type. Test fakes with inherent methods named `u32`/`u64`/`string` shadow trait methods - use UFCS (`EventProperties::u32(&props, ..)`).
- `EventRecord::user_buffer()` is private (1.2.0 and 1.2.1). `network/windows/payload.rs` casts `&EventRecord` to `&EVENT_RECORD` instead (`#[repr(transparent)]`, a crate detail; size and alignment are asserted at compile time). Recheck that cast on every ferrisetw update, and keep 1.2.0: 1.2.1 changes trace start/stop and its `windows` version.
- `Parser` copies a `String` per property walked and `SchemaLocator` locks per event, so Kernel-Network events are read at fixed offsets (`events.rs`) once `layout_check.rs` has confirmed them against the parser, per event id and trace session. `EtwCounters::net_parser_events` counts events that still took the parser.
- Parser tests need no elevation or session: `SchemaLocator::default()` plus an in-memory `EVENT_RECORD` with provider, id, version and payload resolves through the registered manifest (`SyntheticRecord` in `payload.rs`).
- ferrisetw delivers from one thread per trace, but `UserTrace::stop` does not wait for a running callback, so it can overlap a new session; keep per-session state in the callback closure, not in shared fields.

## regex
- `size_limit` caps the compiled NFA; Unicode `\w+` is ~50 KiB and `\w{50}` ~2.5 MiB, so bound user patterns with `RegexBuilder::size_limit`.

## rustfmt
- `cargo fmt -p` fails when a sibling file has a parse error and touches other files; for scoped formatting use `rustfmt --edition 2021 --config skip_children=true <files>`.

## Event exclusions and settings
- EventSettings stored with a SystemFileChanged exclusion loads without validation, but SetSettings/SetWatchPaths validate the full result; tests needing one in current settings save it with `settings.save_typed` and reload the hub.
- ProcessStats with pid == 2 classifies as Kernel in `memory::model::classify`, so test fixtures need pids >= 10.

## Windows memory counters
- NtQuerySystemInformation(SystemMemoryListInformation=80) answered a non-elevated token without SeProfileSingleProcessPrivilege on Win11 26300 (phnt annotates the privilege on the set side). SYSTEM_MEMORY_LIST_INFORMATION (not in windows 0.62) is 22 ULONG_PTR (176 bytes x64): Zero, Free, Modified, ModifiedNoWrite, Bad, PageCountByPriority[8] (standby), RepurposedPagesByPriority[8], ModifiedPageCountPageFile. Reader enables the privilege only on STATUS_PRIVILEGE_NOT_HELD/ACCESS_DENIED.
- PERFORMANCE_INFORMATION.SystemCache already includes the standby list; never add it to standby. GetPerformanceInfo needs the windows crate feature `Win32_System_ProcessStatus`.

## Pillar client errors
- `Failure::from(PillarError)` collapses BadRequest and Failed into Failure::Failed, so an old service rejecting a new command can only be recognised at the call site.

## Paced canvases
- `kit::Bar` supports `.paced(FramePace)` like `Gauge` and `Sparkline`; Overview `wants_frames` is always false because tile easing is driven by paced canvases.

## Windows Installer events (`installs/windows/msi_log.rs`)
- `MsiInstaller` 1033/1034 `<Data>` is `product, version, language, status, manufacturer, (NULL)` (status is index 3, never the last); 11707/11724 hold `Product: <name> -- <text>`; `<Binary>` is hex starting with the 38-byte braced product code.
