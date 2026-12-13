# FAQ

Audience: people with a quick question about Arcane Uplink.

## Does Arcane Uplink send my data anywhere?

No monitoring data leaves your computer. The service contacts the network only for update checks, the reachability targets you add, the notification channels you configure and name lookups of remote addresses. See [Privacy and permissions](privacy-and-permissions.md).

## Why does Windows say "Windows protected your PC"?

The installers are not signed with a code-signing certificate. Select More info, then Run anyway. You can verify the download first ([Install on Windows](install-windows.md#verify-the-download)).

## Do I need administrator rights?

To install, yes. To use the app, mostly no. A few service settings need the app started as administrator on Windows. On Linux, members of the `arcane-uplink` group change targets, alert rules, channels and everyday settings without a prompt, while a few protected settings, such as storage, the local API and event settings, ask an administrator to authorize them. See [Privacy and permissions](privacy-and-permissions.md#what-needs-administrator-rights).

## Does Storage upload or index my files?

No. A scan runs on your computer as you and the results stay there, saved per user ([Privacy and permissions](privacy-and-permissions.md#where-it-is-stored)). Scans run as an administrator are not saved.

## Why is my drive's used space larger than the scan?

The scan counts what it could read. Folders it could not read, the system's own files and other users' data show as "Not accounted for". See [Storage](screens.md#storage) for how to measure more of it.

## What is the "service"?

The Arcane Uplink service is a background program that does the collecting and keeps history and alert rules, so monitoring continues when the app is closed. The app is the window you look at. The service is shown as "Arcane Uplink Agent" in Windows Services and as `arcane-uplink-agent` on Linux.

## Why does the app say it is in limited mode?

The service is not running or not reachable. See [First run](first-run.md#limited-mode).

## What is the difference between an event and an alert?

Events are the activity log of what changed. Alerts are problems raised by your rules. Events have the criticality levels Log, Event, Notify and Alert. See [Events and criticality levels](events-and-criticality.md).

## Does it work with a screen reader?

No. The app does not expose the information screen readers need. It can be used from the keyboard (Tab, Shift+Tab, Enter, Space and Escape). See [Accessibility](README.md#accessibility).

## Can I use it on macOS?

Releases are built for Windows and Linux only.

## Why is the CPU temperature missing on Windows?

Windows reads CPU temperature from the thermal zones your PC firmware reports. Many desktops report none or a fixed value, so the reading can be missing. A virtual machine never shows one, because the host's sensors are not passed through; the Temperatures tab says so and names the hypervisor. The Temperatures tab says why and can install or start the optional PawnIO driver for the CPU's own sensor. See [Troubleshooting](troubleshooting.md#cpu-temperature-is-missing-or-constant-on-windows).

## How do I keep widgets running when I close the window?

Turn on "Closing the window keeps Arcane Uplink running in the tray" in Settings > OS and "Keep widgets open while the app is in the tray" on the Widgets page. See [Tray icon](tray.md).

## How do I get my data out?

Software, Reachability targets, history and incidents can be exported as CSV or JSON from their pages.

## How do I update?

Settings > Updates, or the update button in the sidebar. See [Updates](updates.md).

## Where do I report a problem?

Open an issue on the [Arcane Uplink issue tracker](https://gitlab.wobig.tech/applications/arcane-uplink/-/issues). You need a free account on that GitLab site. Attach the app log ([Troubleshooting](troubleshooting.md#where-files-are)).
