# Tray icon

Audience: people who want Arcane Uplink to keep running in the background.

The tray icon (system tray on Windows, status area on Linux) lets Arcane Uplink keep running with its window closed. It shows the unread count of your [events](events-and-criticality.md) as a badge on the icon. Events at the Event, Notify and Alert levels count; Log events never do.

## Tray menu

Right-click the tray icon. The menu has:

- A status header: whether the service is connected and how many monitors are running or have a problem. A monitor this computer does not support by design is not counted as a problem
- Open the main window, or hide it
- Events, with the unread count when there is one
- Hide or show all [widgets](widgets.md). It is greyed out until you have added a widget
- Make widgets interactive, which appears only while a widget has click-through on
- Quit

Left-click the icon to bring the main window to the front and open the page you chose in **Settings > OS** under "When I click the tray icon or a notification, open". The same choice decides which page opens when you click a desktop notification. The options are Events, Overview, Alerts and "Last page I viewed". Events opens on the Log tab and Alerts opens on the Active tab, even if you were on another tab before. "Last page I viewed" returns to whatever was open.

Quit closes the app and its widgets. It does not stop the Arcane Uplink service, which keeps collecting data.

## Keep running when the window closes

By default, closing the window quits the app. To keep it in the tray instead, in **Settings > OS**:

1. On GNOME only, under Tray icon, turn on "I can see the tray icon" once you can see the Arcane Uplink icon in the top bar. This is a safety check: if you cannot see the icon, you may not be able to reopen the window. Other desktops skip this step
2. Turn on "Closing the window keeps Arcane Uplink running in the tray"

![Settings, OS tab](images/settings-os.png)

If the system has no tray icon, the tab says "No tray icon available" and closing the window quits the app.

On GNOME, the tray icon needs the "AppIndicator and KStatusNotifierItem Support" extension. When the extension is not found, the tab says "Tray extension not found" and offers **Install tray extension**. GNOME Shell asks you to confirm, then downloads and installs it from extensions.gnome.org. If the tab asks you to log out and back in, do that to finish. If GNOME does not allow installing extensions, install your distribution's package instead (`gnome-shell-extension-appindicator` on Debian, Ubuntu and Fedora). Without the extension, keep the setting off.

Widgets stay open while the app is in the tray only if "Keep widgets open while the app is in the tray" is on, on the Widgets page. See [Widgets](widgets.md#widgets-and-the-tray).

## Start when you sign in

Turn on "Start Arcane Uplink when I sign in" in **Settings > OS**. The app then starts at sign-in with its window kept in the tray. To see the window instead, also turn on "Show the window when it starts at sign-in". It is off by default. Without a tray icon the window is always shown. The switch is greyed out while your system applies the change.

## Next steps

- [Settings](settings.md)
- [Troubleshooting](troubleshooting.md)
