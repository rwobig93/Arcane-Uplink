# Settings

Audience: people changing how Arcane Uplink behaves.

Open **Settings** in the sidebar. It has seven tabs. Settings that belong to the app (theme, animations, tray) apply immediately and are stored for your account only. Settings that belong to the service (data storage, local API, logging, updates) are loaded from the service when you open the tab and need the service to be connected.

| Tab | What it controls |
|---|---|
| [Appearance](#appearance) | Theme, interface scale, window frame, graphics mode, animations, background effects, the disk shown on Overview |
| [Data storage](#data-storage) | How long history is kept and how often readings are taken |
| [Network](#network) | Home location, idle connections, speed units, adapter speeds |
| [Notifications](#notifications) | Desktop notifications |
| [Service](#service) | Service status, logging detail, the local API |
| [OS](#os) | Start at sign-in, running as administrator, tray icon, what a click opens, reset preferences |
| [Updates](#updates) | Update checks and installs |

## Appearance

Themes, the interface scale, the window frame, the graphics mode, motion and effects, and the Overview disk. See [Themes](themes.md).

- **Background animation speed**: None, Slow, Default or Fast. Sets how fast the animated background of the current theme moves, and None keeps it still. It applies to every theme and has no effect when Background effects is Off or Animations is Off
- **Control fill**: Glassy, Default or Solid. Sets how solid buttons, inputs and chips look. Glassy lets the most of the surface behind them show through, Solid the least. It applies to every theme
- **Graphics mode**: Automatic, GPU or Software. Software is slower but works on any computer. Choosing a different mode asks "Restart now?": choose **Restart now** to reopen the app on the same page in the new mode, or **Later** to apply it the next time the app starts. Until then the setting shows "Applies after a restart". Choosing the mode that is already running asks nothing
- **Glass blur**: when you pick a glass theme in a window that started without glass, the app asks "Restart now?" once. Choose **Restart now** to reopen the app with real glass blur, or **Later** to keep the theme painted opaque until the next start; the Theme panel shows "Glass blur applies after the app restarts" meanwhile
- **Tray badge colours**: Theme or High-contrast red. Theme draws the unread badge on the tray icon in the theme's danger colour, with digits chosen to stay readable. High-contrast red uses the same red and white digits in every theme
- **Interface scale**: 90%, 100% (default), 110%, 125% or 150%. Makes text and controls larger or smaller in the main window, widgets and menus, on top of the scaling set in your operating system. It applies immediately and needs no restart
  - Widgets and menus grow and shrink with their content and keep their place on screen. A widget that would grow past the edge of its screen is moved inside, and goes back to its own place at a smaller scale. The main window keeps its size on screen, unless the larger scale needs a bigger window
  - Only the scales whose smallest main window fits your screen are listed. On a 1366 x 768 screen these are 90%, 100% and 110%. If you move to a smaller screen, the largest scale that fits is used and your choice is kept for the larger one
- **Rounded window corners**: off by default. Rounds the corners of the app window, and **Corner radius** sets how far they curve, from 4 to 24 pixels. It has no effect with the System window frame, which draws its own corners, and the window stays square while it is maximised or, on Windows, snapped to fill the screen's height or width
  - On Windows, rounded corners need the GPU graphics mode, and they appear after the app restarts unless the current theme already uses glass blur. When you turn the setting on, the app asks "Restart now?": choose **Restart now** to reopen the app on the same page with rounded corners, or **Later** to apply them the next time the app starts. Once the window is rounded, the radius changes immediately and turning the setting off squares the window without a restart. With the Software graphics mode the setting is unavailable, and the reason is shown beside it
  - On Linux, rounded corners need a running desktop compositor and the GPU graphics mode, and they appear after the app restarts. When you turn the setting on, the app asks "Restart now?": choose **Restart now** to reopen the app on the same page with rounded corners, or **Later** to apply them the next time the app starts. Once the window is rounded, the radius changes immediately and turning the setting off squares the window without a restart. Without a compositor or with the Software graphics mode the setting is unavailable, and the reason is shown beside it. The window stays square while it is maximised or uses the System frame, and some window managers draw no shadow around it
  - On X11, the app follows the compositor while it runs: if compositing is turned off, the rounded window turns square until compositing is back. If the app started without a compositor and you start one later, the app asks to restart
- **Smooth chart scrolling**: on by default. Live charts in the main window glide between samples. Widgets have their own "Smooth animations" switch. Charts stay still when reduced motion is on or effects are Off. Turn it off to save CPU on slower computers
- **Animations**: "Match system" follows your operating system's reduce-motion setting, "Off" replaces animations with instant changes, "On" always animates
- **Background effects**: Automatic, Off, Low or High. These are the animated backgrounds some themes draw, such as rain or grids. Automatic picks a level that suits your graphics hardware. Lower it if the app feels slow
- **Time zone**: System default or any IANA zone such as Europe/Berlin. Every time shown in the app, including chart axes and day groupings, uses this zone and follows daylight saving per timestamp. Times end with the zone abbreviation, such as CST, instead of a UTC offset. Exports stay in UTC and 24-hour. Quiet hours keep using this computer's own time zone
- **Clock**: 24-hour (the default) or 12-hour. Shows times as 14:05 or 2:05 PM. Quiet hours keep using 24-hour `HH:MM`

![Settings, Appearance tab: time zone and clock](images/settings-time.png)

- **Disk shown on Overview**: which disk the Overview page measures for disk activity and disk space. The default is your system disk

## Data storage

Controls how long the service keeps data. Shorter periods save disk space.

![Settings, Data storage tab](images/settings-data-storage.png)

| Setting | Meaning |
|---|---|
| Detailed readings kept for (hours) | Every reading as it was taken |
| Minute history kept for (days) | One summary per minute (default 14, 1 to 365). Settings you saved earlier keep their value |
| Hourly history kept for (days) | One summary per hour |
| Event log kept for (days) | How long events, alert history, software changes, reliability records and reachability incidents are listed. Active alerts and the latest change of each app are always kept, and the record of actions Arcane Uplink took is kept for at least a year |
| Route change history kept for (days) | How long route changes and the paths before them are listed |
| Reachability probe details kept for (days) | How long each probe run and its hop-by-hop results are kept (default 30, 1 to 365). Charts and the path view cannot show anything older. Incident reports for incidents older than this leave out the hop table |
| Network connection history kept for (days) | How far back the Network map timeline can be scrolled (default 14, 1 to 90). Older connection records are deleted, and also go first among the per-connection data if the database size limit is reached |
| Maximum database size (GB) | The most disk space history may use (default 4, 1 to 64). See [Sizing the database](#sizing-the-database) |
| Take a reading every (seconds) | How often resource readings are taken |
| Record which apps use CPU, memory and disk | On by default. Records the apps using the most CPU, memory and disk every 10 seconds for the per-app charts on the Resources History tab. Turning it off stops new recording; what was already recorded ages out with the history periods above |
| Read disk health | Linux only, off by default. See [Disk health](#disk-health) |

Resource readings are saved to disk in groups every 5 seconds. Live charts and history still show every reading straight away. Stopping or restarting the service normally loses nothing. If the service crashes or is ended by force, history can miss up to the last 5 seconds of readings, and after a power cut or system crash up to about the last 10 seconds.

Route changes list the hop host names, networks (ASN) and countries as they were known when the route changed. They are not looked up again later, so a hop whose details could not be found at the time shows only its address, and an address reassigned afterwards is not corrected. Route changes recorded before this was added show addresses only.

### Disk health

On Linux, Arcane Uplink can ask your disks every 10 minutes whether they report that they are failing (SMART). The switch does not appear on Windows. It needs the service from the deb, the rpm or the agent tarball, on a system with systemd.

1. Turn on **Read disk health** and choose **Save**. Like the other settings on this tab, it needs administrator rights.
2. If something is missing, a line under the switch says what. Choose **Install** or **Repair** beside it, read what the dialog says and confirm. An administrator must approve.

**Install** appears when `smartmontools` is missing. The deb and rpm only suggest that package, so installing Arcane Uplink does not add it. The button installs it, and the packages it needs, from your system's own package sources. The package starts its own service, `smartd`. **Repair** appears when the disk health socket is stopped or disabled, and turns it on again.

The setup can take several minutes, and it carries on if you leave the page or close the app. Disk health can take up to half a minute to appear afterwards. While something is missing, the **Disk health** panel on the Resources Overview tab says so and links to this tab.

The button is missing where the setup cannot work. The line under the switch then says why, with commands to copy where the app knows them:

| Reason | What to do |
|---|---|
| An administrator turned disk health off on this computer | Nothing. The app does not undo this |
| The system image is read-only, for example Fedora Silverblue | Run the command shown, then restart the computer |
| The app cannot install software on this system | Install `smartmontools` with the system's own tools |
| An app update is running | Open the page again after it has finished |
| The running service is not the installed one, or parts of it are missing | Install the service from the deb, the rpm or the agent tarball |

If a setup fails, the page says why. It can be that another program is installing software, that there is no network or package source for `smartmontools`, or that other packages would change (install the system updates first). For anything else, run `journalctl -u arcane-uplink-disk-setup`.

To do the same by hand:

```bash
sudo apt install smartmontools   # Debian, Ubuntu
sudo dnf install smartmontools   # Fedora
sudo systemctl enable --now arcane-uplink-smart.socket
```

The results are listed per volume in the **Disk health** panel on the Resources Overview tab. A volume that spans several disks shows the worst of them.

| State | Meaning |
|---|---|
| Passed | The disk reports no problem |
| Failing | The disk reports that it is failing. Back up your data |
| Unknown | There is no result. The text beside it says why |

| Unknown because | Meaning |
|---|---|
| Not checked yet | The first check has not finished |
| The disk is asleep and was not woken | A check never wakes a sleeping disk. A disk that was checked before keeps its last result |
| The disk could not be opened | The disk could not be opened or did not identify itself |
| The disk did not answer the check | The check timed out or failed |
| No disk was found behind this volume | The volume could not be traced to a disk |
| This disk does not report its health | The disk has no SMART health to give |

These are not checked: virtual disks, disks connected by USB and disks behind a RAID controller. The check reads only the disk's own overall health verdict. It does not run self-tests, check file systems or show temperatures or single SMART values, and **Passed** does not mean a disk cannot fail.

If nothing can be read, a line under the switch says why. For the helper's log, run `journalctl -u 'arcane-uplink-smart@*'`.

Reading disk health is done by a small helper that runs as root, started by `arcane-uplink-smart.socket`; the service itself gets no access to your disks. To turn the helper off for the whole computer on a deb or rpm install:

```bash
sudo systemctl mask --now arcane-uplink-smart.socket
```

This stays in place across updates. `sudo systemctl unmask arcane-uplink-smart.socket` followed by `sudo systemctl enable --now arcane-uplink-smart.socket` turns it back on.

To keep the app from installing or turning on anything for disk health, on a deb or rpm install:

```bash
sudo systemctl mask arcane-uplink-disk-setup.service
```

The units of the agent tarball cannot be masked.

### When the computer's clock is wrong

A clock that is far ahead would make all history look old enough to delete. Arcane Uplink therefore stops deleting history by age when the clock jumps by more than an hour, or when it is more than 7 days past the last recorded data at start, for example after a long time switched off. Deleting by age starts again once:

- the clock is back at the expected time
- on Linux, the system reports its clock as synchronised
- or the service has run for 24 hours without another jump, which is the only sign on Windows

Until then history can be kept longer than the periods above. The maximum database size still applies

### Sizing the database

At the default periods each recorded series (one measurement of one disk, network adapter or app group, for example) uses up to about 5.5 MB. A typical computer records 60 to 120 series, so history takes roughly 330 to 660 MB, plus connection, reachability and event data.

| Series recorded | Disk space for history | Smallest size limit that fits |
|---|---|---|
| 100 | about 550 MB | 1 GB |
| 500 | about 2.75 GB | 4 GB (default) |
| 2000 | about 11 GB | 12 GB |

Each field shows its allowed range. Detailed readings cannot be kept longer than minute history, and minute history cannot be kept longer than hourly history. Choose **Save**. If the new settings shorten any period, a dialog titled "Delete older history?" warns that older readings are deleted at the next cleanup and that this cannot be undone. The history limits and the reading settings (interval and per-app recording) are saved separately: if only one of them fails, a message says which was saved and which was not, and the fields that were not saved keep what you typed.

Changing these settings needs administrator rights (see [Privacy and permissions](privacy-and-permissions.md#what-needs-administrator-rights)). If the app is not allowed, it shows "Changing how long history is kept needs Arcane Uplink started as administrator."

### Compacting the database

The **Database** panel below the settings shows the size of the database file and whether history cleanup returns the space it frees to the disk. A database created by an older version reuses freed space inside the file but keeps the file at its largest size until it is compacted once.

The service compacts such a database by itself when it starts, if the file is at most 256 MiB and the disk has at least twice the file size free. Otherwise the panel says why it did not, for example "Not compacted when the service started: the file is over 256.0 MiB, the most the service compacts by itself."

Choose **Compact database** to compact it now, whatever its size. Compacting needs free disk space of about twice the file size. New readings wait until it finishes, which can take a few minutes for a large database, and are then recorded. The panel shows the progress and then the result, for example "Compacted: 1.2 GiB to 640.0 MiB." Compacting needs administrator rights, like changing the settings above.

## Network

- **Home location**: used to draw connection lines on the Network map. Choose **Use my current location** to ask your operating system (which may use Wi-Fi to find you) or paste both coordinates into the one field, for example 27.447334, -41.846271, and choose **Save location**. Degrees-minutes-seconds also work. **How to get coordinates** shows how to copy them from Google Maps: right-click the spot and click the coordinates at the top of the menu. **Clear** removes it. Arcane Uplink does not send your location anywhere.
- **Network live view**: "Hide idle connections after (seconds)". Connections that stop sending data stay on the Network > Live tab and show how long they have been idle, then are hidden after this time. The default is 15 seconds. Needs the service
- **Network speed units**: show speeds in bits per second (Kbps, Mbps, Gbps) or bytes per second (KiB/s, MiB/s, GiB/s). It applies throughout the app. Byte units are binary, so 1 MiB/s is 1024 KiB/s
- **Web lookups**: choose which site opens for IP address lookups (default ipinfo.io), host name lookups (default whois.com) and web searches (default DuckDuckGo). Choose **Custom URL** to use another site: type an https address and put `{query}` where the address or search text goes, for example `https://www.example.com/search?q={query}`. Use it once, only after the site name. Save is unavailable while the address is invalid, and the message under the field says why. **Use default** goes back to the built-in site. Nothing is sent to the chosen site until you click a lookup in a right-click menu
- **Network adapter speed**: the app uses each adapter's speed to work out how busy each connection is. If the detected speed is wrong, type the correct speed in Mbps for that adapter and choose **Save**. **Clear** goes back to the detected speed (or 1 Gbps if none was detected)

## Notifications

![Settings, Notifications tab](images/settings-notifications.png)

- **Show system notifications** turns desktop notifications for alerts and events on or off. The unread badge and in-app messages are not affected
- **Notification channels** explains where alerts are sent and links to Alerts > Channels. See [Alerts and channels](alerts-and-channels.md)
- **When an event is excluded**: what happens to an event that matches an exclusion (see [Excluded events](events-and-criticality.md#excluded-events)). **Log** (the default) records it quietly: it is listed in the log but never unread, with no notification and no alert. **Ignore** drops it, so it is not recorded at all. The choice applies to every event type. Changing it needs the service, and needs administrator approval while System file changed has exclusions

## Service

- **Service** panel: the connection state ("Connected" with the service version, access level and uptime), the state of each part of the service (Working, Starting, Limited, Not available, or Not supported here when this computer cannot provide it by design, such as no eBPF support in the Linux kernel), and **Logging detail**: Errors only, Warnings, Normal, Detailed or Very detailed. Use Detailed only when support asks, because it writes more to the log
- **Restart service**: restarts the service when monitoring looks stuck. Choose it, then confirm. Monitoring pauses for a few seconds and your history is kept. The button shows "Restarting..." and a message appears when the service is back. If it is not back within 30 seconds, the panel shows the steps to start it by hand. The button is unavailable while the app is not connected, and a service that is too old to restart itself shows those steps instead
- **Proxy**: how the service reaches the internet, see [Use a proxy](#use-a-proxy)
- **Local API**: a read-only web address that scripts and dashboards on this computer can use to read your monitoring data. It is off by default and only reachable from this computer

To use the local API:

1. Choose **Create access token**. Copy it right away: it is shown only once, and creating a new token stops the old one working
2. Optionally change the port (default 9713)
3. Turn on "Turn on the local API" and choose **Save**
4. Use the "Example command" shown, for example `curl -H "Authorization: Bearer <your token>" http://127.0.0.1:9713/v1/reachability`

Turning the local API on or off, changing its port and creating a token need administrator rights.

### Use a proxy

The proxy applies to what the service sends: update checks and downloads, IP location databases, Discord, Slack, ntfy, Gotify and webhook notifications, and HTTP checks. Changing or testing it needs administrator rights.

1. Open **Settings > Service** and find **Proxy**
2. Choose **Manual**
3. Enter the address, for example `http://proxy.example.com:3128`
4. If the proxy asks for a sign-in, enter the user name and password
5. Choose **Save**, then **Test**. The test requests the update address with the saved setting, so save first

| Choice | Effect |
|---|---|
| Environment variables | The default. The service uses its own `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` and `NO_PROXY`, see [Set the proxy variables](#set-the-proxy-variables) |
| Manual | The address you enter, for both `http://` and `https://` destinations |
| No proxy | The service connects directly and ignores the variables |

- **Addresses that skip the proxy**: host names, domains, IP addresses or ranges such as `203.0.113.0/24`, separated by commas
- **Always direct**: this computer, private network addresses, and names that only exist locally (a name without a dot, or ending in `.local`, `.internal`, `.localhost` or `.home.arpa`)
- **Sign-in**: the password is stored by the service and never shown again. **Replace** and **Remove** change it. It belongs to one address: saving another address, or changing between `http://` and `https://`, deletes it, so enter it again
- **In use now** shows the proxy for `http://` and `https://` addresses and whether it comes from this setting or from a variable
- With an `http://` proxy the user name and password cross the network unencrypted

Update and location database downloads follow redirects only to public addresses.

Not supported:

- SOCKS proxies, proxy scripts (PAC) and automatic discovery
- NTLM and Kerberos sign-in
- The proxy settings of Windows or your desktop, which the service does not read
- Email through a proxy
- The proxy settings of apt, dnf and winget. Set those in the tool itself
- A separate choice per check. Use the addresses that skip the proxy instead

Ping, TCP, DNS and TLS checks and route traces always connect directly.

### Set the proxy variables

Only the variables of the service count, not those of your account. Write `http://` or `https://` proxy addresses. A variable that cannot be used, such as a `socks5://` address, makes the requests that would need it fail instead of connecting directly.

Linux:

1. Run `sudo systemctl edit arcane-uplink-agent`
2. Add:

   ```ini
   [Service]
   Environment="HTTPS_PROXY=http://proxy.example.com:3128"
   Environment="HTTP_PROXY=http://proxy.example.com:3128"
   Environment="NO_PROXY=intranet.example.com"
   ```

3. Run `sudo systemctl restart arcane-uplink-agent`

Windows:

1. In PowerShell run as administrator, set the variables for the whole computer. Other programs see them too:

   ```powershell
   [Environment]::SetEnvironmentVariable('HTTPS_PROXY', 'http://proxy.example.com:3128', 'Machine')
   [Environment]::SetEnvironmentVariable('HTTP_PROXY', 'http://proxy.example.com:3128', 'Machine')
   ```

2. Restart the computer, so that the service sees them

Other users of the computer may be able to read these variables, so enter a password in the **Manual** setting instead.

## OS

![Settings, OS tab. The Administrator rights panel appears only for administrators on Windows](images/settings-os.png)

- **Startup**: "Start Arcane Uplink when I sign in" and "Show the window when it starts at sign-in". The second is off by default, so a sign-in start keeps the window in the tray, and can be changed only while the first is on. Without a tray icon the window is always shown. See [Tray icon](tray.md#start-when-you-sign-in)
- **Administrator rights** (Windows, administrators only): "Always run as administrator". Off by default. When it is on, Arcane Uplink asks Windows for administrator rights (a UAC prompt) each time you open it, so changes that need them work without the "Run as administrator" step. It takes effect the next time the app starts. If you decline the prompt, the app starts without administrator rights and says so. With "Start Arcane Uplink when I sign in" also on, the app starts at sign-in with administrator rights and no prompt, through a Windows Task Scheduler task. Only an app running as administrator can add or remove that task, so if you change either switch while it is not, a message offers **Run as administrator** and the panel says what is still waiting; until then the app asks for administrator rights at sign-in, or keeps starting with them. The panel shows "Running as administrator" while it has them. Standard users and Linux do not see this panel. See [Privacy and permissions](privacy-and-permissions.md#running-the-app-as-administrator-windows) before turning it on
- **Tray icon**: "I can see the tray icon" (GNOME only), "Install tray extension" (GNOME, when the extension is not found) and "Closing the window keeps Arcane Uplink running in the tray". See [Tray icon](tray.md)
- **When I click the tray icon or a notification, open**: Events, Overview, Alerts or "Last page I viewed"
- **Reset preferences**: resets your theme, window and display options (including the remembered window size and position), home location and tray choice to their defaults. A dialog titled "Reset saved preferences?" asks you to confirm. A backup copy of your current preferences is saved next to the preferences file first and its location is shown after the reset. It also turns off "Always run as administrator", so starting at sign-in goes back to starting without administrator rights, and removes saved Storage scans. Your alerts, history and service settings are not affected

## Updates

Update checks and installs. See [Updates](updates.md).

On Linux this tab also has **Restart the app after an update**, on by default. It belongs to the app, so you can change it when the service is not connected. See [The app after an update on Linux](updates.md#the-app-after-an-update-on-linux).

![Settings, Updates tab](images/settings-updates.png)

## Next steps

- [Updates](updates.md)
- [Privacy and permissions](privacy-and-permissions.md)
