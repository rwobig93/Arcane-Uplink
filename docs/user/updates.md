# Updates

Audience: people keeping Arcane Uplink up to date.

The Arcane Uplink service checks the project's GitHub release page for a newer version. When one exists, the app tells you and, on most installs, can install it for you.

The service contacts github.com and its release download host. Only if GitHub cannot be reached or returns an unusable answer does it ask the project's GitLab release page (gitlab.wobig.tech) instead. A package that fails to download is retried from the other source when both list the same version and checksum. Every package is verified with its checksum and signature before it installs, whichever source it came from.

Behind a proxy, set it in **Settings > Service** ([Use a proxy](settings.md#use-a-proxy)). Update checks and downloads follow redirects only to public addresses. On Linux, apt and dnf use their own proxy settings for anything they download during an install.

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

If an automatic install fails before the installer starts, for example because the download was cut off, the service tries again inside the time window: after 10 minutes, 30 minutes, 2 hours and 12 hours, five attempts per version in total. Once the installer has started, the service does not start it again for that version by itself. You can still choose **Retry install**.

Turning on "Install updates automatically" does not need administrator rights. What gets installed does not change: only a newer release with a valid signature is installed.

## What happens when you install an update

Every download is checked before anything runs: its SHA-256 hash must match the release, and its minisign signature must verify against the key built into the service. A file that fails is not installed.

| Install type | How updates work |
|---|---|
| Windows installer | The service runs the new installer silently, restarts itself and reopens the app for the same user |
| Linux deb | The service hands the package to a small root helper that installs it with `apt-get`, then restarts the service |
| Linux rpm | The same, using `dnf` (or `rpm -U` without dnf) |
| AppImage and agent tarball | Notify only: the app shows that a new version exists and links to the release page. Download the new file yourself |
| Flatpak app | Install the bundle of the new release [by hand](install-linux.md#install-the-flatpak). The service updates as its own install type does, in the rows above |

In the Flatpak app, **Install update** installs only the service. When the app is older than the service, it says so and links the release page.

On Linux the helper is started through polkit, which grants the `arcane-uplink` service account the right to start only that one update unit. If polkit refuses that, the app tells you to install the new package yourself.

When the service starts again after an update, it compares its version with the one it tried to install. **Settings > Updates** then shows "Last update" with the result, and an update that did not install is also recorded in Events. This works for updates started by a version newer than 1.4.0.

### The app after an update on Linux

A deb or rpm upgrade replaces the app while it is still running. When the service that answers is newer than the app, the app restarts itself on the same page, and a window that was closed to the tray stays closed. This also applies to automatic installs and to an upgrade you run yourself, for example with `apt upgrade`.

The restart waits while a dialog, an export, a delete or an unsaved change is open, and follows when that ends. Until then the app shows "Arcane Uplink was updated" with a **Restart now** button. **Restart now** does not wait, so save your changes first.

To restart the app yourself instead, turn off **Restart the app after an update** in **Settings > Updates**. It is on by default. The app tries to restart by itself only once: if that fails, use **Restart now**.

The update to the first version that can do this does not restart the app, because the older app is still the one running. Quit it and open it again once.

The app does not restart itself for an AppImage, a Flatpak or the agent tarball, or after going back to an older version. On Windows the installer closes and reopens the app.

### If an install takes long on Linux

After 10 minutes the app shows "Still installing" instead of "Installing", and **Settings > Updates** shows a command to see what the installation is doing:

```bash
systemctl status arcane-uplink-update
```

| The output shows | What to do |
|---|---|
| A wait for a lock or for another process | Another package manager is at work, such as the system's automatic updates. Let it finish or close it. The update then continues by itself. `apt` waits at most 5 minutes for this and then the update fails, so you can choose **Retry install** |
| A download that does not move on | Check the internet connection |
| The same package script for a long time | Save your work and restart the computer. The shutdown gives the installation up to 15 minutes to finish. If `apt` then reports an interrupted installation, run `sudo dpkg --configure -a` |

Arcane Uplink never stops the installation, because that could damage the installed packages. Until it ends you cannot start another install. The app shows the real result when it ends, also if the service restarts meanwhile.

### If an install fails

The tab shows "Failed" with the reason and offers **Retry install**.

| The app says | What to do |
|---|---|
| "The download did not finish" | Check the internet connection and try again |
| "The system certificate store is missing" | Install the `ca-certificates` package, restart the service and try again |
| "The download did not pass verification, so it was not installed" | Try again later |
| "The update could not be saved to disk" | Free up disk space and try again |
| "The installer could not be started" | Restart the computer and try again |
| "This system does not let the service install updates" | Download the new version from the release page and install it yourself |
| "The installer stopped with an error" or "The installer ran, but the version did not change" | Try again, or install the new version from the release page yourself |

### The copy of your database

Some versions change the format of the database, which cannot be undone. Before that happens the service keeps a copy named `store.db.pre-upgrade` in its [data folder](troubleshooting.md#where-files-are), next to `store.db`. The next such update replaces it. The copy holds your settings and history as they were before the update, and you can delete it when you no longer need it.

No copy is made when the database is larger than 256 MB, or when the disk has less free space than three times the database plus 64 MB. The update continues without it.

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
