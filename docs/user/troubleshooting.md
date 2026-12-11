# Troubleshooting

Audience: people fixing a problem with Arcane Uplink.

## Where files are

| What | Windows | Linux |
|---|---|---|
| App log (`uplink-ui.log`, rolls to `uplink-ui.log.1`) | `%LOCALAPPDATA%\ArcaneUplink\logs` | `$XDG_STATE_HOME/arcane-uplink/logs`, by default `~/.local/state/arcane-uplink/logs` |
| Preferences folder `dev.arcaneuplink.app` | `%APPDATA%\dev.arcaneuplink.app` | `$XDG_CONFIG_HOME/dev.arcaneuplink.app`, by default `~/.config/dev.arcaneuplink.app` |
| Service log | `%ProgramData%\ArcaneUplink\logs` (administrators only) | `journalctl -u arcane-uplink-agent`, and files in `/var/log/arcane-uplink` |
| Service data | `%ProgramData%\ArcaneUplink` | `/var/lib/arcane-uplink` |

Inside the preferences folder:

| File | Holds |
|---|---|
| `ui.json` | Theme, display, window, graphics mode and the page a tray or notification click opens |
| `tray.json` | The close-to-tray choice |
| `widgets.json` | Your widget layout |
| `themes/` | Custom themes |

If one of these files is damaged, the app renames it to `<name>.bad` (for example `ui.json.bad`) and starts with defaults. Send the app log along with a problem report. For more detail in the service log, set **Settings > Service > Logging detail** to Detailed, and set it back afterwards.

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

If the app is connected but monitoring looks stuck, open **Settings > Service** and choose **Restart service**. If the service does not come back within 30 seconds, follow the steps above to start it.

The banner's **How to fix this** button shows these steps in the app.

![The How to fix this dialog](images/degraded-fix-dialog.png)

## A setting will not save and mentions administrator

Cause: some changes need elevation (see [Privacy and permissions](privacy-and-permissions.md#what-needs-administrator-rights)).

Fix:

- Windows: close Arcane Uplink and start it with "Run as administrator", make the change, then start it normally again
- Linux: approve the administrator authorization prompt when it appears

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

## An in-app update does not install on Linux

On Ubuntu 22.04 the polkit version ignores the rule that lets the service start the update helper, so the install is refused and the app shows the reason. Download the new package from the release page and install it yourself. AppImage and tarball installs only notify you about new versions.

## CPU temperature is missing or constant on Windows

Arcane Uplink reads CPU temperature from the thermal zones your PC firmware reports. Many desktop boards report no zone or a fixed value, so the Resources > Temperatures tab shows no temperature. The firmware or board vendor decides whether a zone is exposed ([Screens](screens.md#resources)).

The CPU panel states the specific reason and offers a fix where there is one:

- PawnIO is not installed: select **Enable CPU temperature**
- PawnIO is installed but its driver is not running: select **Start PawnIO**. If it still does not run, select **Repair PawnIO**
- **How to enable** shows the manual commands (`winget install namazso.PawnIO`, `sc.exe start PawnIO`) and the pawnio.eu address
- For any other reason, such as test-signing mode or a CPU with no supported sensor, the panel only explains what to change

Each action asks for administrator approval. See [CPU temperature driver (Windows)](privacy-and-permissions.md#cpu-temperature-driver-windows).

On a virtual machine (QEMU, KVM, VMware, VirtualBox, Hyper-V, Xen, Parallels or a cloud instance) no CPU temperature exists, because the host does not pass its sensors through. The tab then says the PC is a virtual machine, names the hypervisor and offers no "Check again" button. Drive and battery temperatures can still appear if the virtual hardware reports them.

## Route traces show no hops

TCP and UDP route traces need the Windows Firewall rules the installer adds. Check that the group "Arcane Uplink" exists:

```powershell
Get-NetFirewallRule -Group 'Arcane Uplink'
```

If it is empty, run the installer again. ICMP traces do not need the rules.

## An app shows as Unknown process

The service groups every process it cannot identify under one app called "Unknown process", instead of one entry per process. A process can be unidentified when its program file cannot be read or when it has not been identified yet. If many apps show this way, make sure the service is running: it identifies processes with elevated rights, and the app on its own cannot.

## Network hides connections from other accounts

On Linux, full network monitoring needs the optional kernel component (eBPF) that ships with the service. When it cannot load on your system, the service falls back to reading socket tables, which only covers the service's own connections. The Network page then shows the notice "Connections from other accounts are hidden because full network monitoring is unavailable". Other apps are missing from the tables until the kernel component loads. Check that your kernel allows eBPF and restart the service, then see the service log for the reason.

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

## The app is slow or the window is blank

- In **Settings > Appearance**, set "Background effects" to Low or Off and "Animations" to Off
- In **Settings > Appearance**, set "Graphics mode" to Software or GPU and restart. Software works on any computer but is slower. The About page shows which mode is in use

## The window has black corners on Linux

Rounded window corners are see-through, and only a running desktop compositor can show that. The app turns the window square within a second of compositing being turned off. If black corners stay:

- Turn compositing back on in your desktop settings, or restart the app
- To keep the window square, turn off **Rounded window corners** in **Settings > Appearance**

## Reset your preferences

Use **Settings > OS > Reset preferences**. It resets your theme, window and display options, home location and tray choice, and saves a backup of your previous preferences next to them first. Alerts, history and service settings are not changed.

To reset by hand, close the app, then rename or delete `ui.json`, `tray.json` or `widgets.json` in the preferences folder (see [Where files are](#where-files-are)).

## Report a problem

If nothing here fixes it, open an issue on the [Arcane Uplink issue tracker](https://gitlab.wobig.tech/applications/arcane-uplink/-/issues) (you need a free account on that GitLab site). Describe what you did and what happened, give your Arcane Uplink version (shown on the About page) and operating system, and attach the app log from [Where files are](#where-files-are).

## Next steps

- [Report a problem](https://gitlab.wobig.tech/applications/arcane-uplink/-/issues)
- [FAQ](faq.md)
- [Privacy and permissions](privacy-and-permissions.md)
