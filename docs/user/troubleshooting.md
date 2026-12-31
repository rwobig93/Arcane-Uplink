# Troubleshooting

Audience: people fixing a problem with Arcane Uplink.

## Where files are

| What | Windows | Linux |
|---|---|---|
| App log (`uplink-ui.log`, rolls to `uplink-ui.log.1`) | `%LOCALAPPDATA%\ArcaneUplink\logs` | `$XDG_STATE_HOME/arcane-uplink/logs`, by default `~/.local/state/arcane-uplink/logs` |
| Preferences folder `dev.arcaneuplink.app` | `%APPDATA%\dev.arcaneuplink.app` | `$XDG_CONFIG_HOME/dev.arcaneuplink.app`, by default `~/.config/dev.arcaneuplink.app` |
| Service log | `%ProgramData%\ArcaneUplink\logs` (administrators only) | `journalctl -u arcane-uplink-agent`, and files in `/var/log/arcane-uplink` |
| Service data | `%ProgramData%\ArcaneUplink` | `/var/lib/arcane-uplink` |

The Flatpak app keeps both under `~/.var/app/dev.arcaneuplink.app`: the preferences folder is `config/dev.arcaneuplink.app` and the app log is in `.local/state/arcane-uplink/logs`.

Inside the preferences folder:

| File | Holds |
|---|---|
| `ui.json` | Theme, display, window, graphics mode and the page a tray or notification click opens |
| `tray.json` | The close-to-tray choice |
| `widgets.json` | Your widget layout |
| `themes/` | Custom themes |

If one of these files is damaged, the app renames it to `<name>.bad` (for example `ui.json.bad`) and starts with defaults. When `ui.json` is intact but one of its values cannot be read, only that setting goes back to its default and a copy of the file is kept as `ui.json.bad`. If the app cannot write `ui.json`, it shows "Could not save your preferences": free some disk space or give your account write access to the preferences folder, then change a setting again. Send the app log along with a problem report. For more detail in the service log, set **Settings > Service > Logging detail** to Detailed, and set it back afterwards.

## The app says it is not connected or shows limited mode

Cause: the Arcane Uplink service is not running, or your account is not allowed to talk to it. The banner says which: "Not connected" means the service is stopped or missing, and "No access" means it runs but your account is not in the `arcane-uplink` group.

Fix:

- Windows: start "Arcane Uplink Agent" in Services, or run `Start-Service ArcaneUplinkAgent` in PowerShell as administrator. If it is not listed, run the installer again
- Linux, "Not connected": run `sudo systemctl enable --now arcane-uplink-agent`
- Linux, "No access": add your user to the group, then open the app with the new group (or sign out and back in):

```bash
sudo usermod -aG arcane-uplink "$USER"
```

```bash
sg arcane-uplink -c uplink-ui
```

- Linux AppImage: the AppImage has no service. Install the agent tarball ([Install on Linux](install-linux.md))

The Flatpak app has no limited mode: it shows no data until it is connected, and its badge says "Not connected" for every cause. Read the banner's headline:

- "Not connected to the Arcane Uplink service": install or start the service. If you installed it while the app was running, quit the app from the tray and open it again
- "No access to the Arcane Uplink service": add your user to the group with the `usermod` command above, then log out and back in. `sg` does not apply to the Flatpak
- "This Flatpak setup is not supported": this computer's `bwrap` is setuid. Use the deb, rpm or AppImage

If the app is connected but monitoring looks stuck, open **Settings > Service** and choose **Restart service**. If the service does not come back within 30 seconds, follow the steps above to start it.

The banner's **How to fix this** button shows these steps in the app.

![The How to fix this dialog](images/degraded-fix-dialog.png)

## The app says the service is a different version

Cause: the app and the Arcane Uplink service come from releases too far apart to talk to each other. An app and a service one release apart still connect; newer features may then be missing until both match. The banner names the half to update: "The Arcane Uplink service needs an update" or "This app needs an update".

Fix:

- "This app needs an update": close Arcane Uplink completely (also from the tray) and open it again. An app left running during an upgrade is the usual cause. If the message stays, install the latest version
- "The Arcane Uplink service needs an update": install the latest version ([Windows](install-windows.md), [Linux](install-linux.md)), which updates the service too
- Flatpak: updating the app does not update the service, and updating the service does not update the app. Install the latest deb, rpm or agent tarball for the service, or the latest [bundle](install-linux.md#install-the-flatpak) for the app

## The service does not start after installing an older version

Cause: the service's data was already upgraded by a newer version, and an older version cannot read it. Going back to an older version is not supported. The service log says "the database was written by a newer version of Arcane Uplink", and the service stops instead of restarting over and over.

The installers warn about this. On Windows the installer asks before it installs an older version, and a silent install refuses with exit code 7. The deb and rpm packages install it and print a warning.

Fix: install the newer version again. To start over with no history instead, stop the service, move the service data folder (see [Where files are](#where-files-are)) somewhere else, and start the service.

## Settings and history are gone after a restart

Cause: the service's database was damaged, for example by a power cut or a failing disk, so the service set it aside and started with a new one. The Events page shows "Arcane Uplink started with a new database", and the service status mentions it for a day. Alert rules, channels, targets and other service settings were in the old database too, so they start over.

The old database is not deleted. It is in the service data folder (see [Where files are](#where-files-are)) under a name with the date and time in UTC, for example `store.damaged-20261226-013005.db`. Files with the same name plus `-wal`, `-shm` or `-journal` belong to it, so keep them together.

Fix:

- Set up your rules, channels and targets again
- Check the disk for errors, above all if this happens more than once
- To try to get data back, copy the damaged files to another folder and use a SQLite recovery tool on the copy
- Delete the damaged files when you no longer need them. The service never deletes them itself

The service keeps at most three damaged databases. If the database is damaged again after that, the service stops, and its log says how many are kept. Check the disk, move the files with `damaged` in their name somewhere else, and start the service again.

A database that is locked, not readable by the service, on a full disk or written by a newer version is never set aside.

## A setting will not save and mentions administrator

Cause: some changes need elevation (see [Privacy and permissions](privacy-and-permissions.md#what-needs-administrator-rights)).

Fix:

- Windows: close Arcane Uplink and start it with "Run as administrator", make the change, then start it normally again
- Linux: approve the administrator authorization prompt when it appears

## Permission errors on Linux

Membership in the `arcane-uplink` group grants two things:

- The app can connect to the service. A new membership takes effect for this only after you sign out and back in, or when you start the app with `sg arcane-uplink -c uplink-ui` (not for the Flatpak). Until then the app shows "No access"
- Everyday changes save without a prompt: targets, alert rules, channels, quiet hours, event types, marking events read and update settings. This takes effect as soon as you are added to the group, from any session. Protected settings and actions on the machine still ask for an administrator password ([Privacy and permissions](privacy-and-permissions.md#what-needs-administrator-rights))

Check that your account is in the group. The list must include `arcane-uplink`:

```bash
id -nG "$USER"
```

If a change is still refused, the service log says why. Each refused change writes a "request denied" line with the reason:

```bash
journalctl -u arcane-uplink-agent | grep -E "request denied|polkit"
```

| The app says | Cause | Fix |
|---|---|---|
| "You do not have permission to do this. Check that your account is in the arcane-uplink group" | Your account is not in the group | Add it as shown in [The app says it is not connected or shows limited mode](#the-app-says-it-is-not-connected-or-shows-limited-mode) |
| "The system's authorization service refused this change" | The system's permission files for Arcane Uplink are missing or out of date | Install the package again, for example `sudo apt install --reinstall arcane-uplink` or `sudo dnf reinstall arcane-uplink` |
| "The system's authorization service could not be reached" | The polkit service is not running | Run `sudo systemctl start polkit` and try again |
| "The service could not identify the program that asked for this change" | The app's process could not be checked | Close Arcane Uplink completely and open it again |

The package installs these permission files. Check that all three exist:

```bash
sudo ls -l /usr/share/polkit-1/actions/dev.arcaneuplink.policy /usr/share/polkit-1/rules.d/50-arcane-uplink.rules /var/lib/polkit-1/localauthority/10-vendor.d/dev.arcaneuplink.pkla
```

## `rpm -V sudo` lists /etc/sudoers.d as changed

Symptom: on Fedora or RHEL, `rpm -V sudo` shows `.M.......` for `/etc/sudoers.d`.

Cause: Arcane Uplink gives its service account read access to this folder, so that new, changed and removed files in it are reported. The service sees file names, sizes and times. It cannot read files that only `root` can read, which is how sudo's files are normally set up. The folder's owner and permissions stay as they were.

Fix: none is needed. Uninstalling Arcane Uplink removes the access.

To switch the access off and keep Arcane Uplink, stop it from being applied again:

```bash
sudo touch /etc/tmpfiles.d/arcane-uplink-sudoers.conf
```

Then remove it from the folder:

```bash
sudo setfacl -x u:arcane-uplink /etc/sudoers.d
```

Changes in the folder are then no longer reported. `rpm -V` still lists the folder until the whole access list is removed. This command also removes any entries you added yourself:

```bash
sudo setfacl -b /etc/sudoers.d
```

`setfacl` is in the package `acl`. If it was not installed when you uninstalled Arcane Uplink, the access is still there: install `acl` and run the commands above.

## I cannot find the tray icon, or the window will not come back

Cause: closing the window keeps the app in the tray, but your desktop does not show the icon.

Fix: on GNOME, choose **Install tray extension** in **Settings > OS**, or install the "AppIndicator and KStatusNotifierItem Support" extension yourself. If the app is still running, start Arcane Uplink again from the Start menu or application menu: the running copy shows its window. Then turn off "Closing the window keeps Arcane Uplink running in the tray" in **Settings > OS**.

## A widget ignores right-clicks

Cause: click-through is on for that widget.

Fix: choose **Make widgets interactive** in the tray menu, or switch off "Let clicks pass through to windows below" for the widget on the Widgets page ([Widgets](widgets.md#click-through)).

## Widgets disappeared when I closed the window

Cause: widgets hide with the main window unless the app stays in the tray.

Fix: see [Widgets and the tray](widgets.md#widgets-and-the-tray). To bring hidden widgets back, choose Show widgets in the tray menu, or open the main window.

## "The last update check failed"

Causes and fixes:

- No release is published yet, so there is nothing to find. This is expected before the first public release
- No internet connection: connect and choose **Check now**
- Linux without `ca-certificates`: install the `ca-certificates` package and restart the service

See [Updates](updates.md).

## Updates, notifications or checks fail behind a proxy

Start with **Settings > Service**: **In use now** shows the proxy the service uses, and **Test** says why the update address is not reached. See [Use a proxy](settings.md#use-a-proxy).

| You see | Cause | Fix |
|---|---|---|
| "the proxy refused the user name or password, or needs them (HTTP 407)" | Sign-in is missing or wrong | Enter the user name and password again. NTLM and Kerberos are not supported |
| "the proxy did not open a connection to the destination" | The proxy blocks the host or port, or cannot reach it | Allow it on the proxy, or add it to the addresses that skip the proxy |
| An HTTP status such as 502, 503 or 403 for an `http://` check, although the target is fine | The answer can come from the proxy, and looks the same as one from the target | Check the proxy's log, or add the target to the addresses that skip the proxy |
| "the proxy in the environment variables cannot be used" | A variable holds a `socks5://` or otherwise unusable address | Correct or remove it ([Set the proxy variables](settings.md#set-the-proxy-variables)), or choose **Manual** or **No proxy** |
| A name is not found, but the proxy could reach it | Names without a dot and names ending in `.local`, `.internal`, `.localhost` or `.home.arpa` never go to the proxy | Use a name this computer can resolve |
| Email fails, or ping, TCP, DNS and TLS checks fail | These never use a proxy | Allow the direct connection in your network |

## Linux says `libc6 (>= 2.39)` or `GLIBC_2.39 not found`

The system's glibc is older than Arcane Uplink needs. Use Ubuntu 24.04, Debian 13, Fedora 40 or a newer system ([Install on Linux](install-linux.md#requirements))

## An in-app update does not install on Linux

If the app says "This system does not let the service install updates", polkit refused to let the service start the update helper. Choose **Open release page** in the sidebar, download the new package and install it yourself. AppImage and tarball installs only notify you about new versions.

If the app shows "Still installing", the installation is running and waits for something. See [If an install takes long on Linux](updates.md#if-an-install-takes-long-on-linux).

## CPU temperature is missing or constant on Windows

Arcane Uplink reads CPU temperature from the thermal zones your PC firmware reports. Many desktop boards report no zone or a fixed value, so the Resources > Temperatures tab shows no temperature. The firmware or board vendor decides whether a zone is exposed ([Screens](screens.md#resources)).

The CPU panel states the specific reason and offers the one fix that matches it. **Check again** makes Arcane Uplink look at PawnIO right away and shows "Checking...", then "Checked at" the local time and the result. The **Details** block under the explanation lists what was found (driver version, driver service state, device id and problem code, last Windows error, Memory integrity) with a Copy button for support requests.

| What the panel says | Button or guidance |
|---|---|
| PawnIO is not installed | **Enable CPU temperature** |
| PawnIO's driver is installed but its device is missing, so Windows never loads it | **Repair PawnIO** |
| PawnIO's device is disabled | **Turn on PawnIO** |
| PawnIO's device has a problem or failed while opening or reading | **Restart PawnIO** |
| An older PawnIO driver is installed but not running | **Start PawnIO**, then **Repair PawnIO** if it still does not run |
| The installed PawnIO driver is too old | **Repair PawnIO** |
| Windows needs a restart to finish a PawnIO change | Restart Windows yourself; Arcane Uplink never restarts it |
| Windows blocked the PawnIO driver | None. Arcane Uplink does not ask you to turn off Windows security features, so the CPU temperature stays unavailable on this PC |
| The Arcane Uplink service could not open PawnIO | None. Make sure the Arcane Uplink service is installed and running |
| Test-signing mode, a missing or mismatched sensor module, or a CPU with no supported sensor | None. The panel explains what to change |

**How to enable** shows the same fix as copyable commands (`winget install namazso.PawnIO`, `pnputil /enable-device`, `pnputil /restart-device`, `sc.exe start PawnIO`) and opens the pawnio.eu page. If a fix does not work, the panel tells you and offers the next step: **Restart PawnIO** or **Start PawnIO** escalates to **Repair PawnIO**, and a repair that does not help asks you to restart Windows.

Each fix asks for administrator approval and nothing runs without your click. See [CPU temperature driver (Windows)](privacy-and-permissions.md#cpu-temperature-driver-windows).

On a virtual machine (QEMU, KVM, VMware, VirtualBox, Hyper-V, Xen, Parallels or a cloud instance) no CPU temperature exists, because the host does not pass its sensors through. The tab then says the PC is a virtual machine, names the hypervisor and offers no "Check again" button. Drive and battery temperatures can still appear if the virtual hardware reports them.

## Route traces show no hops

TCP and UDP route traces need the Windows Firewall rules the installer adds. Check that the group "Arcane Uplink" exists:

```powershell
Get-NetFirewallRule -Group 'Arcane Uplink'
```

If it is empty, run the installer again. ICMP traces do not need the rules.

## The likely cause points at a hop that replies fine

Routers often answer trace probes slowly or not at all while forwarding your traffic normally (ICMP rate limiting). Arcane Uplink only names a hop when the loss or delay it shows carries on to the destination, and Hop details lists the measured reasons. If a hop shows loss but later hops and the destination do not, it is not blamed. The likely cause is a best guess from the data, so check the evidence in Hop details before contacting a provider.

## The report shows no evidence

Incidents recorded before the evidence was kept have none, and their details and reports say "No evidence was recorded for this incident". New incidents record it. For a route change the report compares the two routes it was given, and hop timings are left as "-" when no trace near the change had them.

## An app shows as Unknown process

The service groups every process it cannot identify under one app called "Unknown process", instead of one entry per process. A process can be unidentified when its program file cannot be read or when it has not been identified yet. If many apps show this way, make sure the service is running: it identifies processes with elevated rights, and the app on its own cannot.

## New apps or the app list could not be loaded

Cause: the service did not answer the request, for example while it is starting, stopped or busy. The New apps tab then shows "Could not load new apps" (or "New apps could not be loaded" when the list is empty) with the reason, and the History tab shows "App list unavailable" above its chart.

Fix: make sure the service is running (see [The app says it is not connected or shows limited mode](#the-app-says-it-is-not-connected-or-shows-limited-mode)), then press **Retry** on the New apps tab, or pick another range on History. The History chart keeps working for all apps while the app list is unavailable.

## Network hides connections from other accounts

On Linux, full network monitoring needs the optional kernel component (eBPF) that ships with the service. When it cannot load on your system, the service falls back to reading socket tables, which only covers the service's own connections. The Network page then shows the notice "Connections from other accounts are hidden because full network monitoring is unavailable". Other apps are missing from the tables until the kernel component loads. Check that your kernel allows eBPF and restart the service, then see the service log for the reason.

## The Waiting tab says pressure is unavailable (Linux)

The Waiting tab reads Linux pressure stall information (PSI). Your kernel needs to be version 4.20 or later with PSI turned on. If the tab says this kernel does not report pressure stall information, add `psi=1` to the kernel boot options, reboot, and check that `/proc/pressure/cpu` exists. Inside a container the service falls back to the pressure of its own cgroup when the system-wide files are hidden, which needs cgroup v2.

## Older Removed and Installed entries became one Updated entry

After upgrading, the first time the service starts it merges older pairs of Removed and Installed entries that were really one update into a single Updated entry in Software and Events. This happens once. A copy of the database is kept as `store.db.pre-install-repair` beside the database until the next start. Pairs that cannot be told apart safely, such as two versions installed side by side, stay as recorded.

## Reliability shows nothing on Linux

The Software page's Reliability tab explains why when no source can be read, and says nothing was recorded when a source is readable but the chosen range is empty. Pick a longer range before assuming a source is broken.

On Linux, the Reliability records come from the systemd journal: app crashes caught by systemd-coredump, failed services, out-of-memory kills, kernel faults and unexpected shutdowns. The service reads the journal through the `systemd-journal` group, which the installed service unit adds. If the page says the journal is not readable, check that the service runs with that group:

```bash
systemctl show arcane-uplink-agent -p SupplementaryGroups
```

The result should be `SupplementaryGroups=systemd-journal`. If it is empty, reinstall the package, or add the line `SupplementaryGroups=systemd-journal` to the `[Service]` section with `sudo systemctl edit arcane-uplink-agent`, then restart the service:

```bash
sudo systemctl restart arcane-uplink-agent
```

App crashes only appear when systemd-coredump handles crashes. It does by default on Fedora and Arch; on Debian and Ubuntu install the `systemd-coredump` package.

### Unexpected shutdowns are not checked

Unexpected shutdowns are found by reading the logs of earlier boots, so the journal must keep logs across reboots. When it does not, the page says the journal is not persistent. Create the journal folder and restart the journal service:

```bash
sudo mkdir -p /var/log/journal
```

```bash
sudo systemctl restart systemd-journald
```

Shutdowns before this change cannot be checked. Things to know about these records:

- A shutdown is reported the next time the computer starts, not when it happens
- A forced restart or power-off (`systemctl reboot -ff` or `poweroff -ff`) skips the clean shutdown steps and is reported as unexpected
- A computer that loses power while suspended or hibernated is reported as unexpected only if the last boot never started a clean shutdown
- Only boots from the last 30 days are checked

## The drive is full but the folders are small

- Linux: a deleted file that a program still has open keeps its space. On the Storage tab, open "Deleted files still in use" and choose **Check for deleted files still in use**, then restart the program that holds it
- Windows: restore points, hibernation and other system files take space no folder scan lists. Run a **Fast scan with administrator approval**, or choose **Measure with administrator rights** on a folder, to see more of the "Not accounted for" space ([Storage](screens.md#storage))

## A Storage action needs administrator rights or fails

- "Administrator approval was cancelled. Nothing was changed." - you closed or cancelled the Windows prompt. Choose the action again and approve it
- "Approval took too long. Try again." - the prompt was left open. Choose the action again
- "Windows is set to refuse administrator requests from this account. Ask an administrator." - a Windows policy blocks the prompt for this account. An administrator has to change it or do the action
- "Reinstall Arcane Uplink to use this." or "Update the Arcane Uplink service to use this." - the helper is missing or the service is older than the app. On Linux the AppImage has no privileged actions; install the deb or rpm
- "Another program is using this item. Close it and try again." - use **Force delete...** and end the programs it lists
- "Fast scan was not used: ..." - the scan ran normally instead; the message names the reason ([Storage](screens.md#fast-scan-windows))

## The app is slow or the window is blank

- In **Settings > Appearance**, set "Background effects" to Low or Off and "Animations" to Off
- In **Settings > Appearance**, set "Graphics mode" to Software or GPU and restart. Software works on any computer but is slower. The About page shows which mode is in use

## Show in folder only opens the folder

On Linux, selecting a file needs a file manager that offers the `org.freedesktop.FileManager1` service on the session bus (Files, Dolphin, Nautilus and Thunar do). Without one, **Show in folder** opens the file's folder and says so. On Windows the file is selected in Explorer.

## The window has black or grey corners

Rounded window corners are see-through, and the window must have been opened that way: turning **Rounded window corners** on asks for a restart, and the corners stay square until then. On Windows they also need the GPU graphics mode. On Linux, only a running desktop compositor can show see-through corners, and the app turns the window square within a second of compositing being turned off. If black or grey corners stay:

- Restart the app after turning the setting on
- On Linux, turn compositing back on in your desktop settings, or restart the app
- To keep the window square, turn off **Rounded window corners** in **Settings > Appearance**

## Reset your preferences

Use **Settings > OS > Reset preferences**. It resets your theme, window and display options, home location and tray choice, and saves a backup of your previous preferences next to them first. Alerts, history and service settings are not changed.

To reset by hand, close the app, then rename or delete `ui.json`, `tray.json` or `widgets.json` in the preferences folder (see [Where files are](#where-files-are)).

## Report a problem

If nothing here fixes it, open an issue on the [Arcane Uplink issue tracker](https://github.com/rwobig93/Arcane-Uplink/issues/new/choose) (you need a free GitHub account). Describe what you did and what happened, give your Arcane Uplink version (shown on the About page) and operating system, and attach the app log from [Where files are](#where-files-are).

## Next steps

- [Report a problem](https://github.com/rwobig93/Arcane-Uplink/issues/new/choose)
- [FAQ](faq.md)
- [Privacy and permissions](privacy-and-permissions.md)
