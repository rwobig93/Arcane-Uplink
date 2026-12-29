# First run

Audience: people opening Arcane Uplink for the first time.

When the app opens it connects to the Arcane Uplink service. If the connection works you see live data on the Overview page. If not, the app runs in limited mode and tells you how to fix it.

## Open the app

- Windows: Start menu, "Arcane Uplink"
- Linux: your application menu, "Arcane Uplink" (the program is `uplink-ui`)

The window opens centred the first time. After that it remembers its size, position and whether it was maximised, and opens centred on the main display again if the display it was on is gone. On Wayland only the size is remembered, because the compositor places the window.

The left sidebar lists the pages: Overview, Resources, Software, Network, Reachability, Alerts, Events, Widgets, Settings and About. [Screens](screens.md) describes each one.

## Check that the service is connected

Open **Settings > Service**. When the app is connected it shows a "Connected" badge and the service version and uptime. The About page also shows the service version.

## Limited mode

If the service is not running, the app still starts but shows a banner that the service is not running and only basic data is available. The Flatpak app shows no data until the service is connected. Select the banner's button ("How to fix this") for steps for your system.

![The limited mode banner](images/degraded-banner.png)

Windows:

1. Open the Start menu, search for Services and open it.
2. Find "Arcane Uplink Agent" and choose Start. Or run this in PowerShell as administrator:

```powershell
Start-Service ArcaneUplinkAgent
```

If the service is not listed, run the installer again ([Install on Windows](install-windows.md)).

Linux:

```bash
sudo systemctl enable --now arcane-uplink-agent
```

If the system says the service does not exist, install the package again ([Install on Linux](install-linux.md)). On Linux your user must also be in the `arcane-uplink` group, with a fresh login after adding it.

Pages that need the service show a message such as "Events need the Arcane Uplink service" until it is running.

## Things to set up early

- Pick a theme in **Settings > Appearance** ([Themes](themes.md))
- Set a home location in **Settings > Network** so the Network map can draw connection lines
- Add the servers you care about on **Reachability** (the Targets tab)
- Add a notification channel and a rule on **Alerts** ([Alerts and channels](alerts-and-channels.md))
- Decide how closing the window behaves in **Settings > OS** ([Tray icon](tray.md))
- Add a [widget](widgets.md) if you want live numbers on your desktop

## Next steps

- [Screens](screens.md)
- [Settings](settings.md)
- [Troubleshooting](troubleshooting.md)
