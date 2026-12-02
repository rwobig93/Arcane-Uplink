# Arcane Uplink user guide

Audience: people who install and use Arcane Uplink on Windows or Linux.

Arcane Uplink is a desktop monitor for your computer. It shows live CPU, memory, disk, GPU and network use, which apps talk to the network, what was installed or changed, and whether the servers you care about are reachable. It records what changes as events and can raise alerts to your desktop, email, Discord, Slack, ntfy, Gotify or a webhook. Small widgets can sit on your desktop, and a tray icon keeps it running in the background.

Everything is stored on your computer. See [Privacy and permissions](privacy-and-permissions.md) for what is collected and what needs administrator rights.

## Start here

1. Install: [Windows](install-windows.md) or [Linux](install-linux.md)
2. Open the app and follow [First run](first-run.md)
3. Read [Screens](screens.md) for a tour of every page

## Pages

| Page | What it covers |
|---|---|
| [Install on Windows](install-windows.md) | Installer, the SmartScreen warning, verifying the download |
| [Install on Linux](install-linux.md) | deb, rpm, AppImage and the agent tarball, verifying downloads |
| [First run](first-run.md) | What you see when the app opens and how to connect it to the service |
| [Screens](screens.md) | One section per page of the app |
| [Themes](themes.md) | Switching, duplicating, editing, importing and exporting themes |
| [Widgets](widgets.md) | Desktop widgets, window modes, click-through |
| [Events and importance levels](events-and-criticality.md) | The event log, "Log only", "Notify" and "Alert" |
| [Alerts and channels](alerts-and-channels.md) | Rules, notification channels, quiet hours, acknowledging and snoozing |
| [Tray icon](tray.md) | Tray menu, closing to the tray, start at sign-in |
| [Settings](settings.md) | Every Settings tab |
| [Updates](updates.md) | Checking for and installing Arcane Uplink updates |
| [Privacy and permissions](privacy-and-permissions.md) | What is collected, what leaves your computer, what needs administrator rights |
| [Uninstall](uninstall.md) | Removing the app and its data |
| [Troubleshooting](troubleshooting.md) | Log and config locations, limited mode, resetting preferences |
| [FAQ](faq.md) | Short answers |

## Accessibility

Arcane Uplink does not support screen readers. The graphics toolkit it uses (iced 0.14) exposes no accessibility tree, so assistive technology cannot read the app. The app can be used from the keyboard: Tab and Shift+Tab move between buttons and fields, Enter or Space presses the focused button, and Escape closes dialogs. Settings > Display can turn animations off.

## Development

Building from source and contributing are covered in the [project README](../../README.md) and [CONTRIBUTING](../../CONTRIBUTING.md).

<!--
Screenshots required for docs/user/images/ (PNG). Each is referenced by the page named in brackets.
- overview.png: Overview page with live data [screens.md]
- resources-live.png: Resources > Overview tab [screens.md]
- network-live.png: Network > Live tab [screens.md]
- network-map.png: Network > Map tab with a home location [screens.md]
- installs-inventory.png: Installs > Inventory tab [screens.md]
- reachability-status.png: Reachability > Status tab [screens.md]
- alerts-active.png: Alerts > Alerts tab with an active alert [alerts-and-channels.md]
- alerts-rule-editor.png: the rule editor dialog [alerts-and-channels.md]
- events-log.png: Events > Log tab [events-and-criticality.md]
- events-detail.png: an event detail dialog [events-and-criticality.md]
- events-types.png: Events > Event types tab [events-and-criticality.md]
- widgets-page.png: Widgets page [widgets.md]
- widget-desktop.png: a widget on the desktop [widgets.md]
- widget-menu.png: the widget right-click menu [widgets.md]
- tray-menu.png: the tray menu [tray.md]
- settings-appearance.png: Settings > Appearance [themes.md]
- settings-os.png: Settings > OS [settings.md]
- settings-data-storage.png: Settings > Data storage [settings.md]
- degraded-banner.png: limited mode banner with the "How to fix this" dialog [first-run.md]
- smartscreen.png: the Windows SmartScreen warning with "More info" [install-windows.md]
- about.png: the About page [screens.md]
-->
