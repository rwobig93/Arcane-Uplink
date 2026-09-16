# PawnIO licensing boundary

Audience: developers working on Windows CPU temperature collection (`crates/uplink-collectors/src/resources/windows/pawnio/`).

## What PawnIO is

[PawnIO](https://github.com/namazso/PawnIO) is a signed, non-blocklisted Windows kernel driver that executes small, signed "Pawn modules" and exposes them to user mode through a single device, `\Device\PawnIO`, via `DeviceIoControl`. Reading CPU die temperatures on Windows otherwise requires kernel access; Arcane Uplink never uses WinRing0 or any driver on Microsoft's vulnerable-driver blocklist.

## The license and why it is compatible

PawnIO's driver is GPL-2.0-or-later with an exception: independent programs that communicate with it solely through the device IOCTL interface are not considered derivative works and are not bound by the GPL. Arcane Uplink is MIT licensed. This module only ever opens `\Device\PawnIO` and issues `DeviceIoControl` calls (see `device.rs`); it does not link `PawnIOLib.dll` and contains no Pawn source. That IOCTL-only boundary is what makes using PawnIO from an MIT-licensed agent permissible.

Upstream PawnIO modules (`IntelMSR.bin`, `AMDFamily17.bin`, from `namazso/PawnIO.Modules`) are LGPL-2.1-or-later, not GPL. Arcane Uplink authors no Pawn modules and never modifies the upstream ones.

## What Arcane Uplink does and does not ship

- The PawnIO driver is **not bundled**. The user installs it themselves from the [official installer releases](https://github.com/namazso/PawnIO.Setup/releases).
- PawnIO modules are **not bundled**. The user downloads the signed, unmodified upstream `.bin` files from the [official module releases](https://github.com/namazso/PawnIO.Modules/releases) into `%ProgramData%\ArcaneUplink\pawnio-modules`.
- Arcane Uplink's installer and binaries contain no PawnIO driver, module, or `PawnIOLib` code.
- Detection (`detect.rs`) only reads the PawnIO uninstall registry entry; it never downloads or installs anything on the user's behalf.

## Absence handling

Every absence - PawnIO not installed, driver not running, module missing, unsupported CPU, insufficient privilege - is reported as a [`PawnIoStatus`](../crates/uplink-collectors/src/resources/windows/pawnio/source.rs) value with a human-readable reason and, where applicable, an opt-in action URL. It is never treated as an error. `ResourceCapabilities::cpu_temps_requires` and `cpu_temps_action_url` (`crates/uplink-proto/src/resources.rs`) carry that reason and link to the UI.
