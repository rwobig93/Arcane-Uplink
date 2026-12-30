# Privacy and permissions

Audience: people who want to know what Arcane Uplink collects, where it goes and what rights it needs.

Arcane Uplink is a monitor, so it reads a lot about your computer. All of it is stored on your computer. Arcane Uplink has no account, and the project does not receive your monitoring data.

## What is collected

The Arcane Uplink service collects, and the app displays:

- Resource readings: CPU, memory, disk, GPU, network totals and temperatures, and the list of running processes
- Per-app resource history: which apps (and Windows services) used the most CPU, memory and disk, taken every 10 seconds and kept as 10 second, minute and hour summaries for the periods set in Data storage. The history holds the 10 busiest apps per reading, with their names and program paths. You can turn it off in **Settings > Data storage**
- Network activity: which apps use the network, how much, and which remote servers they talk to. Connections that cannot be matched to a program are grouped as "Unknown process"
- Installed programs and packages, and when they were installed, updated, removed or failed
- Devices and hardware that were connected, disconnected or changed, and changes to watched system files
- Results of the reachability checks you set up: speed, packet loss, routes and service checks
- Events and alerts that were recorded, and for each user which events they have read

## Where it is stored

| Data | Location | Who can read it |
|---|---|---|
| Monitoring history, events, alerts, rules, channels | Windows: `%ProgramData%\ArcaneUplink`. Linux: `/var/lib/arcane-uplink` | The service. On Windows only SYSTEM and Administrators can open the folder. On Linux, the `arcane-uplink` account |
| Channel passwords, access tokens and webhook addresses | Windows Credential Manager (Windows). A file readable only by the service (Linux) | The service. The app can replace them but never reads them back |
| Service log | Windows: `%ProgramData%\ArcaneUplink\logs`. Linux: `/var/log/arcane-uplink` and `journalctl -u arcane-uplink-agent` | Administrators |
| Your preferences, themes and widget layout | A per-user folder (see [Troubleshooting](troubleshooting.md#where-files-are)) | Your account |
| App log | A per-user folder (see [Troubleshooting](troubleshooting.md#where-files-are)) | Your account |
| Saved Storage scans (folder and file names and sizes of the last scan of each drive) | Windows: `%LOCALAPPDATA%\dev.arcaneuplink.app\storage`. Linux: `~/.cache/dev.arcaneuplink.app/storage` (or `$XDG_CACHE_HOME`). Scans run as administrator are never saved | Your account |

How long history is kept is set in **Settings > Data storage** ([Settings](settings.md#data-storage)).

## What leaves your computer

Arcane Uplink contacts the network only for these reasons:

- Update checks: the service fetches a small file from the project's GitHub release page (github.com and its release download host, and the project's GitLab release page at gitlab.wobig.tech only if GitHub fails) on the schedule in [Updates](updates.md). The request carries no data about your computer. Turn it off with "Check for updates automatically"
- Update downloads, when you or the automatic install setting ask for one
- Reachability targets and service checks: probes to the hosts you added
- Notification channels: alert messages to the email server, Discord, Slack, ntfy, Gotify or web address you configured
- Host name lookups: the service may ask your system's DNS resolver for the names of remote addresses it sees, to label them in the Network pages
- IP location databases: the service downloads the free DB-IP Lite City and ASN databases from `download.db-ip.com` over HTTPS when they are missing and about once a month after that. The request carries no data about your computer or the addresses it sees. A download that is not a valid database is discarded and the previous copy is kept. The databases live in the `geoip` folder of the service data folder. Each download is saved under a new name, such as `dbip-city-lite-1765800000000.mmdb`, and the service deletes the older copy once it has switched to the new one. Files named `dbip-city-lite.mmdb` and `dbip-asn-lite.mmdb` from earlier versions are still used until the next download replaces them. Do not edit or overwrite these files while the service is running

Your home location is used only to draw lines on the Network map. Arcane Uplink does not send it anywhere. "Use my current location" asks your operating system, which may use Wi-Fi to find you. The location of remote servers is looked up in the DB-IP Lite data on your computer, never online ([attribution on the About page](screens.md#about)).

Look up, search and release page buttons, for example in Event details, open the chosen website in your browser only when you click them. The address or text goes to that site, and you can pick the sites in Settings.

The "Search the web" button in a Reliability record opens your browser with a search built from the application name, the error code and the module name, for example `"Widget" "0xC0000005" "ntdll.dll"`. The button's tooltip shows the exact text. Paths, user names, process ids and fault offsets are never part of it, and nothing is sent until you click.

If you use a [proxy](settings.md#use-a-proxy), the service sends these requests through it, except email and private destinations:

- For an `https://` address the proxy sees the host name, the port, the time and the amount of data, not the content. A proxy that decrypts TLS with a certificate your system trusts sees everything
- For an `http://` address it sees and can change the whole request and answer
- It resolves the names itself and decides which address they reach
- Over an `http://` proxy address, its user name and password can be read on the network
- Every local user can see the proxy address and the addresses that skip it. The password is kept like channel credentials and never shown

The app can export tables as CSV or JSON files and save incident reports. These go only where you save them.

## What needs administrator rights

The service runs with elevated rights so it can see network activity per app, watch for installs and run probes that need raw sockets. The app runs as you.

### Windows

- Installing, updating and uninstalling needs an administrator (UAC prompt)
- The service runs as the local system account. The app talks to it over a local pipe, available to signed-in interactive users
- Most settings changes need no extra rights for a normal user
- These changes need Arcane Uplink started as administrator ("Run as administrator"): turning the local API on or off, changing its port or creating its token; changing or testing the proxy; changing how long history is kept; compacting the database; and, in the event settings, changing watched paths and turning System file changed off or lowering its criticality. Turning other event types on or off and changing criticality or thresholds needs no extra rights. The app puts your old values back and tells you when a change is refused
- CPU temperature on Windows comes from the firmware thermal zones and needs no driver or extra rights ([Screens](screens.md#resources)). Many desktop PCs report none; for those you can add the optional PawnIO driver, see [CPU temperature driver (Windows)](#cpu-temperature-driver-windows)

### CPU temperature driver (Windows)

Windows has no built-in way for programs to read the CPU's own temperature sensor. Arcane Uplink can read it through PawnIO, a free, signed driver by a third party (namazso, [pawnio.eu](https://pawnio.eu)). PawnIO is never installed unless you ask for it:

- **During install.** Tick **Show CPU temperature (installs the PawnIO driver)** on the "Optional components" page. It is off by default. A passive or silent install adds PawnIO only when started with `/CPUTEMP=1`. Updates never add it
- **Later, in the app.** When the CPU panel on **Resources > Temperatures** is empty on a PC that is not a virtual machine, the panel says why and offers the fix that matches. Each fix asks for administrator approval through a Windows prompt, and the app does not restart. If you decline the prompt, nothing changes and the panel says so

What the panel can offer, one button per diagnosed reason:

| Reason shown | Action |
|---|---|
| PawnIO is not installed | **Enable CPU temperature** installs PawnIO with the installer bundled with Arcane Uplink. The panel usually shows "CPU package" within a few seconds. If Windows needs a restart, the panel says so. When the bundled installer is missing, **How to enable** shows the manual steps instead |
| PawnIO's driver is installed but its device is missing (another tool removed the device and left the driver) | **Repair PawnIO** reruns the bundled installer, which recreates the device |
| PawnIO's device is disabled | **Turn on PawnIO** runs Windows' own `pnputil /enable-device` for the PawnIO device |
| PawnIO's device has a problem, or failed while opening or reading | **Restart PawnIO** runs Windows' own `pnputil /restart-device` for the PawnIO device |
| An older PawnIO driver is installed but not running | **Start PawnIO** starts the driver. If it still does not run after that, **Repair PawnIO** appears |
| The installed PawnIO driver is too old | **Repair PawnIO** |
| Windows needs a restart to finish a PawnIO change | No button. Restart Windows yourself |
| Windows blocked the PawnIO driver, or the Arcane Uplink service could not open it | No button. The panel explains; Arcane Uplink does not ask you to turn off Windows security features |
| The Arcane Uplink service is not connected, a sensor module is missing or does not match, the CPU has no supported sensor, or Windows is in test-signing or kernel-debugging mode | The panel only explains. Reinstall Arcane Uplink, start the service, or turn off test signing and restart Windows, as the reason says |

After a fix runs, the panel asks the service to look again after 1, 2, 4 and 8 seconds, then says "CPU temperature is back" or "Still not working" with the reason. **Turn on PawnIO** and **Restart PawnIO** run `pnputil.exe` from the Windows `System32` folder with administrator approval and only for the PawnIO device. The service itself never starts, stops, enables or restarts a driver or device on its own; only your click does. **Check again** makes the service look at PawnIO right away, and the **Details** block lists what it found.

**How to enable** opens a dialog with commands you can copy for the fix that applies: `winget install namazso.PawnIO`, `pnputil /enable-device`, `pnputil /restart-device` or `sc.exe start PawnIO` (run in a PowerShell window opened as administrator), and a button that opens [pawnio.eu](https://pawnio.eu).

What it does and does not do:

- PawnIO runs in the Windows kernel. Only the Arcane Uplink service, running as the local system account, opens it, and only to read the CPU package temperature through two small signed PawnIO modules (`IntelMSR` and `AMDFamily17`) shipped with Arcane Uplink. The app itself never talks to the driver
- Windows lets only administrators and the system account open PawnIO. Nothing Arcane Uplink offers lets a standard user reach it
- The service does not use PawnIO in a virtual machine, or while Windows test signing or kernel debugging is turned on
- Uninstalling Arcane Uplink leaves PawnIO installed, because other monitoring tools may use it. To remove it, open **Windows Settings > Apps > Installed apps**, find **PawnIO** and choose **Uninstall**. Windows may ask for a restart if the Arcane Uplink service was using it

The licences and source links for the bundled PawnIO files are in `NOTICE.txt` in the `pawnio` folder of the installation directory.

### Running the app as administrator (Windows)

When a change is refused because it needs administrator rights, the error message has a **Run as administrator** button while the message is showing. The message does not time out while you point at it or one of its buttons has the keyboard focus:

1. Choose **Run as administrator**. Windows shows a UAC prompt
2. Approve it. Arcane Uplink starts again with administrator rights on the same page, and the old window closes
3. Make the change again. The refused change is not repeated for you

If you decline the prompt, "Administrator request was cancelled" appears and the app keeps running as before. If the new window does not take over within about 20 seconds, "Could not run as administrator" appears and the app keeps running. The button is not offered while the app already runs as administrator.

To avoid this step, an administrator can turn on **Settings > OS > Always run as administrator** ([Settings](settings.md#os)). The app then asks for administrator rights each time you open it. If you decline, it starts without them and says so. If it also starts at sign-in, Windows starts it with administrator rights and no prompt, through a Task Scheduler task in the "Arcane Uplink" folder. The task runs only while you are signed in and stores no password. Before turning it on, keep in mind:

- The whole app runs as administrator, not only the protected changes. File dialogs and exported files use the same rights, and a browser it starts to open a link may start as administrator too
- Nothing asks you at sign-in. Other programs running as you can change Arcane Uplink's preference files, and the app reads them with administrator rights when it starts at sign-in
- Uninstalling Arcane Uplink removes the sign-in task for every user. Upgrading by uninstalling the old version first removes it too: turn "Start Arcane Uplink when I sign in" back on afterwards
- Standard users do not see the setting

### Linux

- The deb and rpm install a system service `arcane-uplink-agent` that runs as the unprivileged `arcane-uplink` account with only the network and performance capabilities it needs
- To use the app without limited mode, your user must be in the `arcane-uplink` group. The deb and rpm add the account that installed them; for any other account use `sudo usermod -aG arcane-uplink "$USER"` and sign in again. Signing in again is needed only so the app can connect to the service
- Members of the `arcane-uplink` group can change targets, alert rules, channels, quiet hours and event types, mark events read or unread, check for updates and install the offered update without a prompt. This works from any session, including a remote one such as SSH, so add only accounts you trust with these changes
- Protected settings ask an administrator to authorize the change through polkit: how long history is kept and how often readings are taken, compacting the database, the local API, the proxy, the Network settings, and, in the event settings, changing watched paths and turning System file changed off or lowering its criticality
- Installing the disk health tool or turning its socket back on ([Disk health](settings.md#disk-health)) also asks an administrator through polkit
- Installing an update through the app starts a root helper, allowed by a polkit rule that covers only that one unit

### Flatpak permissions

The Flatpak app runs in a sandbox. These permissions are its access to your computer:

| Permission | Why |
|---|---|
| `--socket=wayland`, `--socket=x11`, `--share=ipc`, `--device=dri` | Windows and graphics. X11 also covers XWayland |
| `--filesystem=/run/arcane-uplink` | The connection to the Arcane Uplink service |
| `--talk-name=org.kde.StatusNotifierWatcher` | Tray icon |
| `--talk-name=org.freedesktop.Notifications` | Desktop notifications |
| `--talk-name=org.freedesktop.FileManager1` | **Show in folder** |
| `--system-talk-name=org.freedesktop.GeoClue2` | "Use my current location" |

It has no network access, no access to your home folder and no access to GNOME Shell. File dialogs, opening links, start at sign-in and reading desktop settings go through your desktop's portals, which need no permission. To see the permissions of the installed app:

```bash
flatpak info --show-permissions dev.arcaneuplink.app
```

### Actions that change the machine

Ending a process, stopping, starting or restarting a service, deleting files and folders, force delete, finding what uses a file, measuring a folder and the Windows fast scan on the Storage tab run through the Arcane Uplink service. Each action is confirmed first, and the service records it as an "Arcane Uplink action" event ([Events and criticality levels](events-and-criticality.md)), including who approved it.

Your own files and processes need no administrator rights. Actions on items you do not own, or that the system protects, need approval, and the menu item says "Needs administrator approval".

- **Windows.** Each confirmed action, and each fast scan, shows one UAC prompt. The prompt is for `uplink-agent.exe` from an unknown publisher, because Arcane Uplink is not code-signed. An administrator approves it. A standard user needs an administrator to type their password, and the action then runs as that administrator. A short-lived helper program carries out the action and exits. If the app already runs as administrator, there is no prompt. If you cancel the prompt, nothing is changed. Windows can also be set to refuse administrator requests from an account ("Windows is set to refuse administrator requests from this account")
- **Linux.** The system asks for an administrator password through polkit. It is remembered for about five minutes, so several actions in a row ask once. The deb and rpm install what this needs. The AppImage has no privileged actions

What the actions never do:

- Every delete is permanent and needs the "I understand this can't be undone" tick. Nothing goes to the Recycle Bin or Trash
- Force delete on Windows finds the programs holding an item open with Restart Manager and lets you end them first. When something stays in use, you can choose "Remove what stays in use at the next restart", and Windows removes it the next time it starts. This works only in folders that standard users cannot change, such as Program Files. Anywhere else, close the program and delete the item again
- System-critical locations and processes are protected and cannot be deleted or ended from Arcane Uplink
- The fast scan reads file names from the drive's file table. Its results include other users' file names, so they are shown once and never saved. Scans run as an administrator are not saved either

### Windows Firewall rules

The Windows installer adds two inbound allow rules in the firewall group "Arcane Uplink", limited to the installed service program: one for ICMPv4 and one for ICMPv6 replies (echo reply, destination unreachable, time exceeded). TCP and UDP route traces need these replies to show the hops between you and a target. ICMP ping and ICMP traces do not. Uninstalling removes the rules.

To remove them yourself, run this in PowerShell as administrator:

```powershell
Get-NetFirewallRule -Group 'Arcane Uplink' | Remove-NetFirewallRule
```

## Local API

The local API is off by default. When you turn it on, it listens only on this computer and needs the access token you created. It is read-only. See [Settings](settings.md#service).

## Next steps

- [Settings](settings.md)
- [Uninstall](uninstall.md): remove the data too
