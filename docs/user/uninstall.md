# Uninstall

Audience: people removing Arcane Uplink.

Removing the program is separate from removing its data. Your preferences, themes and widget layout are stored per user and are not removed by the uninstallers.

Before you start, turn off "Start Arcane Uplink when I sign in" in **Settings > OS**, and quit the app from the tray menu.

## Windows

1. Open Settings > Apps > Installed apps, find "Arcane Uplink" and choose Uninstall. Or run `uninstall.exe` from the install folder (`C:\Program Files\Arcane Uplink` by default).
2. Accept the UAC prompt.
3. The uninstaller stops and removes the Arcane Uplink service, the Windows Firewall rules it added and the Task Scheduler tasks that start the app as administrator at sign-in, then asks "Remove Arcane Uplink's data in ProgramData (logs, cached state)? This cannot be undone." Choose No to keep your history for a later reinstall, or Yes to delete it.

To remove your per-user files as well, delete these folders (see [Troubleshooting](troubleshooting.md#where-files-are)):

- `%APPDATA%\dev.arcaneuplink.app`
- `%LOCALAPPDATA%\ArcaneUplink`

## Linux

Debian and Ubuntu (deb):

```bash
sudo apt remove arcane-uplink
```

This stops and disables the service and keeps your history in `/var/lib/arcane-uplink` and logs in `/var/log/arcane-uplink`. To delete them too:

```bash
sudo apt purge arcane-uplink
```

The `arcane-uplink` system user and group are left in place either way.

Fedora (rpm):

```bash
sudo dnf remove arcane-uplink
```

This also deletes `/var/lib/arcane-uplink` and `/var/log/arcane-uplink`.

Agent tarball (used with the AppImage or the Flatpak). Run from the extracted tarball folder:

```bash
sudo ./uninstall.sh
```

Add `--purge` to delete `/var/lib/arcane-uplink` and `/var/log/arcane-uplink` too.

AppImage: delete the `.AppImage` file.

Flatpak:

```bash
flatpak uninstall dev.arcaneuplink.app
```

To delete its preferences, themes and app log in `~/.var/app/dev.arcaneuplink.app` too, run this instead:

```bash
flatpak uninstall --delete-data dev.arcaneuplink.app
```

This leaves the service installed. Remove it with the steps above for how you installed it.

To remove your per-user files as well (deb, rpm and AppImage), delete these folders:

- `~/.config/dev.arcaneuplink.app`
- `~/.local/state/arcane-uplink` (or `$XDG_STATE_HOME/arcane-uplink`)

## Next steps

- [Install on Windows](install-windows.md)
- [Install on Linux](install-linux.md)
