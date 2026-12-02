# Updates

Audience: people keeping Arcane Uplink up to date.

The Arcane Uplink service checks the project's release page for a newer version. When one exists, the app tells you and, on most installs, can install it for you.

## Check for updates

Open **Settings > Updates**. It shows the current version, when the service last checked, and a **Check now** button.

If a newer version exists, the tab shows "Version <number> is available" with the release notes, a **What's new** button that opens the release page, and, where the install supports it, an **Install update** button. A button in the sidebar footer ("Update to v<number>") offers the same install and shows progress while it downloads and installs.

If a check fails, the tab shows "The last update check failed." with the reason. This is also what you see before the first public release exists, because there is nothing to find yet. It is not a problem with your installation. Other causes are no internet connection, and on Linux a missing `ca-certificates` package (install it and restart the service).

## Automatic checks and installs

| Setting | Default | Meaning |
|---|---|---|
| Check for updates automatically | On | Check when the service starts and then on a schedule |
| Check for updates every ... hours | 12 | Whole hours from 1 to 168 (one week) |
| Install updates automatically | Off | Install a newer verified release without asking |
| Install updates only between | 03:00 to 05:00 | Automatic installs wait for this window, in this computer's time |

Choose **Save** next to the setting you changed. Installing may restart Arcane Uplink.

Turning on "Install updates automatically" needs administrator rights on Windows (start Arcane Uplink as administrator for that one change), because it allows unattended installs by the service.

## What happens when you install an update

Every download is checked before anything runs: its SHA-256 hash must match the release, and its minisign signature must verify against the key built into the service. A file that fails is not installed.

| Install type | How updates work |
|---|---|
| Windows installer | The service runs the new installer silently, restarts itself and reopens the app for the same user |
| Linux deb | The service hands the package to a small root helper that installs it with `apt-get`, then restarts the service |
| Linux rpm | The same, using `dnf` (or `rpm -U` without dnf) |
| AppImage and agent tarball | Notify only: the app shows that a new version exists and links to the release page. Download the new file yourself |

On Linux the helper is started through polkit, which grants the `arcane-uplink` service account the right to start only that one update unit. On Ubuntu 22.04 (polkit 0.105) that rule is ignored, so in-app installs are refused and the app shows the reason. Install the new package manually there.

If an install fails, the tab shows "Failed" with the reason and offers **Retry install**.

## Next steps

- [Settings](settings.md)
- [Troubleshooting](troubleshooting.md)
