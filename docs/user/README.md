# Arcane Uplink user guide

Audience: people who install and use Arcane Uplink on Windows or Linux.

Arcane Uplink is a desktop monitor for your computer. It shows live CPU, memory, disk, GPU and network use, which apps talk to the network, what was installed or changed, and whether the servers you care about are reachable. It records what changes as events and can raise alerts to your desktop, email, Discord, Slack, ntfy, Gotify or a webhook. Small widgets can sit on your desktop, and a tray icon keeps it running in the background.

Everything is stored on your computer. See [Privacy and permissions](privacy-and-permissions.md) for what is collected and what needs administrator rights.

## Start here

1. Install: [Windows](install-windows.md) or [Linux](install-linux.md)
2. Open the app and follow [First run](first-run.md)
3. Read [Screens](screens.md) for a tour of every page

On Linux, Arcane Uplink needs glibc 2.39 or newer, such as Ubuntu 24.04, Debian 13, or Fedora 40 or newer

## Pages

| Page | What it covers |
|---|---|
| [Install on Windows](install-windows.md) | Installer, the SmartScreen warning, verifying the download |
| [Install on Linux](install-linux.md) | deb, rpm, AppImage, Flatpak and the agent tarball, verifying downloads |
| [First run](first-run.md) | What you see when the app opens and how to connect it to the service |
| [Screens](screens.md) | One section per page of the app |
| [Themes](themes.md) | Switching, duplicating, editing, importing and exporting themes |
| [Widgets](widgets.md) | Desktop widgets, window modes, click-through |
| [Events and criticality levels](events-and-criticality.md) | The event log and its levels: "Log", "Event", "Notify" and "Alert" |
| [Alerts and channels](alerts-and-channels.md) | Rules, notification channels, quiet hours, acknowledging and snoozing |
| [Tray icon](tray.md) | Tray menu, closing to the tray, start at sign-in |
| [Settings](settings.md) | Every Settings tab |
| [Updates](updates.md) | Checking for and installing Arcane Uplink updates |
| [Privacy and permissions](privacy-and-permissions.md) | What is collected, what leaves your computer, what needs administrator rights |
| [Uninstall](uninstall.md) | Removing the app and its data |
| [Troubleshooting](troubleshooting.md) | Log and config locations, limited mode, resetting preferences |
| [FAQ](faq.md) | Short answers |

## Accessibility

Arcane Uplink does not support screen readers. The graphics toolkit it uses (iced 0.14) exposes no accessibility tree, so assistive technology cannot read the app. The app can be used from the keyboard: Tab and Shift+Tab move between buttons (including the title bar buttons and the Overview tiles), switches, dropdowns, sliders and fields. Enter or Space presses the focused button, flips a switch or opens a dropdown. The arrow keys, Home and End choose in an open dropdown and move a slider. Escape closes an open dropdown first, then the dialog. A dialog covers the whole window, including the sidebar, and closing it leaves the page where it was. The title bar stays usable with the mouse, so you can still move, minimize, maximize or close the window. Settings > Appearance can turn animations off.

## Development

Building from source and contributing are covered in the [project README](../../README.md) and [CONTRIBUTING](../../CONTRIBUTING.md).
