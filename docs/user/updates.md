# Updates

Audience: people keeping Arcane Uplink up to date.

The Arcane Uplink service checks the project's GitHub release page for a newer version. When one exists, the app tells you and, on most installs, can install it for you.

The service contacts github.com and its release download host. Only if GitHub cannot be reached or returns an unusable answer does it ask the project's GitLab release page (gitlab.wobig.tech) instead. A package that fails to download is retried from the other source when both list the same version and checksum. Every package is verified with its checksum and signature before it installs, whichever source it came from.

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

Turning on "Install updates automatically" does not need administrator rights. What gets installed does not change: only a newer release with a valid signature is installed.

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

## Updating from 0.x to 1.0

Updating from any 0.x release (0.1.0 to 0.5.0) to 1.0 keeps your settings, history, alert rules, Reachability targets, widgets and tray choices. Use **Install update** in the app, or install the new package or installer over the old one. The service restarts during the update and the app reopens.

- The only data that does not carry over is the "alert fired" events recorded by 0.1.0, which are dropped when the history is upgraded
- A newer app setting or widget file is read by an older version without being changed, but values the older version does not know are dropped the next time it saves
- An app left open through the update, or a 0.2.0 to 0.5.0 app talking to the 1.0 service, keeps working. A 0.1.0 app does not connect to the 1.0 service; the app names which half to update, see [Troubleshooting](troubleshooting.md#the-app-says-the-service-is-a-different-version)
- Going back to a 0.x version after the update is not supported. The service stops with the message "the database was written by a newer version of Arcane Uplink"; see [Troubleshooting](troubleshooting.md#the-service-does-not-start-after-installing-an-older-version)
- If an in-app update fails, the tab shows "Failed" with the reason. Choose **Retry install**, or download the installer or package from the release page and install it yourself

## Next steps

- [Settings](settings.md)
- [Troubleshooting](troubleshooting.md)
