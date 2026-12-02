# iced-tray spike

Throwaway standalone workspace proving that tray events, a runtime-rendered unread badge and notification activation reach an `iced::daemon` loop. Not a member of the root workspace.

## Run

```powershell
cd spikes/iced-tray
$env:CARGO_INCREMENTAL = "0"
cargo run -j 4 --bin tray_spike               # interactive: use the tray icon, menu and toasts
cargo run -j 4 --bin tray_spike -- --self-test # scripted run, injects events via the bridge channel
cargo run -j 4 --bin badge_dump -- <out-dir>   # renders badges 0,1,9,10,99 at 16/20/24/32/48 px + sheet.png
cargo test -j 4
```

Dev AUMID (Windows toasts default to the PowerShell AUMID): `scripts/New-DevAumidShortcut.ps1` creates a Start Menu shortcut with `System.AppUserModel.ID`, then set `$env:ICED_TRAY_AUMID` to the printed id before running. `-Remove` deletes it.

## Verification status

| Behaviour | Status |
| --- | --- |
| Workspace builds, `cargo clippy --all-targets -D warnings` clean (Windows) | verified |
| `cargo check --lib --target x86_64-unknown-linux-gnu` (tray-icon `ksni`, notify-rust) | verified (compiles only) |
| Tray created on the loop thread after the first window event; `set_icon` badge swap runs without error for 1, 9, 10, 0 | verified (self-test log) |
| Event channel -> `Subscription` -> `update` (tray click, every menu id, notification activation) | verified with injected events (self-test) |
| Window hide, show, close (process stays alive), reopen from a tray click and from a notification activation | verified with injected events (self-test) |
| Badge visibly correct for 1, 9, 9+ at 16-48 px | verified by image inspection (4 unit tests + rendered sheet) |
| Real left click, real menu clicks, real toast click producing messages | UNVERIFIED (needs a human; the OS callback path is `tray-icon` handler -> bridge) |
| Toast actually appears (`show()` returned Ok) and activation after a hidden or closed window | `show()` verified; click UNVERIFIED |
| Badge legibility inside the real taskbar at 100/125/150/200% | UNVERIFIED |
| Linux KDE and GNOME (AppIndicator) tray, toast action, activation after window close | UNVERIFIED (no Linux host) |

Injected events enter the same channel the OS callbacks use, so they prove the loop plumbing, not the OS-to-callback leg.

## Findings

- **Channel-backed subscription (iced 0.14.0):** `Subscription::run(fn() -> impl Stream)` takes a plain `fn` pointer and `Subscription::map` takes `fn(T) -> O`; no captures. State therefore lives in a process-wide `OnceLock` holding an `UnboundedSender` and a take-once `UnboundedReceiver` (`iced::futures::channel::mpsc::unbounded`); the stream is `iced::futures::stream::iter(rx).flatten()`. Callbacks from any thread call `unbounded_send`. A restarted subscription would find the receiver already taken, so keep the subscription unconditional in the daemon.
- **iced_futures helper:** `iced::stream::channel(size, async |tx| ...)` also exists (`AsyncFnOnce`) but needs the same global receiver to bridge foreign threads, so it adds nothing here.
- **Daemon:** `iced::daemon(boot, update, view)` has no initial window; open one with `window::open(settings)` which returns `(Id, Task<Id>)`. Closing the last window does not exit, so close-to-tray is "close the window"; hide is `window::set_mode(id, Mode::Hidden)`, show is `set_mode(Windowed)` + `gain_focus`, reopen is a fresh `window::open`. `window::close_events()` reports closes.
- **Tray:** `update` runs on the event-loop thread, so creating `TrayIcon` in the handler for the first window-open message satisfies the Windows requirement. `TrayIconEvent::set_event_handler` and `MenuEvent::set_event_handler` (muda, re-exported as `tray_icon::menu`) take handlers called on arbitrary threads. Left click is `Click { button: Left, button_state: Up }`; `with_menu_on_left_click(false)` keeps the menu on right click only. `DoubleClick` is Windows only.
- **Dependencies:** `tray-icon = { version = "0.27", default-features = false }`; on Linux add feature `ksni` (pure D-Bus StatusNotifierItem, no GTK; ksni crate not needed directly). `default-features = false` is required, otherwise the GTK `libappindicator` default is pulled.
- **Badge:** `badge.rs` renders the icon and badge into RGBA at runtime with analytic anti-aliased rounded rects and pre-rendered pixel glyphs (3x5 font below 24 px, 5x7 from 24 px, doubled at 48 px). Label is the count up to 9, then `9+`, no badge at 0; the badge grows into a pill for `9+`. `Tray::set_count` calls `set_icon` and updates the tooltip. Sizes: 16/20/24/32/48 px cover Windows 100/125/150/200/300% plus SNI hosts; the spike hands the OS a single 32 px bitmap and lets it downscale - production should supply the size matching the DPI if 16 px legibility is poor. Output: see `temp/iced-migration/spike-tray-badges/sheet.png`.
- **Toasts, Windows:** `tauri-winrt-notification` 0.8.1 `Toast::new(aumid).on_activated(|action| ..)` fires only in the live process (the UI host raises toasts, so it is alive) and needs an AUMID with a Start Menu shortcut; without one the toast silently does not show, so the default is the PowerShell AUMID. A toast clicked after the process exited does nothing or just starts the app (decided: no COM activator).
- **Toasts, Linux:** `notify_rust::Notification::show()` returns a handle; `handle.wait_for_action(|action| ..)` blocks, so it runs on a thread that sends into the bridge. Actions: `"default"` (body click), named actions, `"__closed"`.

## Recommended module shape (22-4 / 22-5)

- `tray::Tray` (owns `TrayIcon`, menu, `set_count`), `bridge::Bridge` (global channel, handler install, subscription), `notify::show` (platform split), `badge` (pure rendering, unit-tested).
- One `Message::Bridge(BridgeEvent)` arm in the daemon `update` maps events to show-and-focus, window mode changes and navigation.
- Disable close-to-tray when no tray host is present on Linux (`TrayIconBuilder::build` failure, or no `org.kde.StatusNotifierWatcher` owner).

## Blockers and open items

- Human pass on Windows (real click, menu, toast activation with window hidden and closed) and on KDE and GNOME with the AppIndicator extension.
- The GNOME activation path of `wait_for_action` (`"default"`) varies by notification server; confirm during the Linux pass.
