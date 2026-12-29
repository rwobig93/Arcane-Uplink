# Screens

Audience: people using Arcane Uplink day to day.

The sidebar on the left switches between pages. Pages that need the Arcane Uplink service show a message such as "Software needs the Arcane Uplink service" while it is not running (see [First run](first-run.md)). Tabs inside a page can be selected with the mouse, or with Tab and Enter, and the Left, Right, Home and End keys move between tabs. The screenshots in this guide were taken on Windows with sample data; the Linux app looks the same apart from platform-specific wording.

## Right-click menus

Right-click a row, or select it and press Shift+F10 or the Menu key, to open a menu of actions for it. Use Up and Down to move, Enter to choose, and Esc or a click elsewhere to close it. Items that cannot be used right now are greyed out with a short reason underneath, for example "No path is known" or "The path no longer exists". Web lookups name the site they use and send the address or text there only when you choose them; change the sites in [Settings](settings.md#network). Screen readers cannot read these menus.

## Overview

A summary of the machine: tiles for CPU, Memory, Disk activity, Disk space, Network and Reachability, plus the Recent alerts, Recent events and Recent software changes lists. Recent events shows the newest events from the last 7 days, without the Log level. Selecting a tile, with the mouse or with Tab and Enter, opens the page behind it. "View all alerts", "View all events" and "View all software" open the full lists. Choose which disk the tiles measure in [Settings](settings.md#appearance).

The **Zen** switch at the right of the title row shows each tile on one line, without gauges or sparklines, and lists only the newest alert, the newest event and the newest software change. The app remembers your choice.

![The Overview page](images/overview.png)

## Resources

Tabs:

| Tab | What it shows |
|---|---|
| Overview | Live CPU, memory, disk, GPU and network readings, plus CPU, Memory and Disk waiting rings that turn amber at 10% and red at 25%. On Windows the rings are marked "Estimate". On Linux, a Disk health panel lists each volume while [disk health](settings.md#disk-health) is on |
| History | Charts of past readings, for the metrics the service has recorded. Charts and sections with no data in the selected range are hidden. In the CPU cores chart the lines connect, and the tooltip lists the busiest cores first. Beside the CPU cores, Memory used and first disk chart sits a per-app chart (CPU by app, Memory by app, and Disk activity by app on Linux or I/O by app on Windows) showing the 10 busiest apps as stacked bars, with "Other" for everything else. Windows services that share one program, such as svchost, appear as separate entries. On Windows, I/O counts disk, network and device traffic; on Linux it counts disk activity only, and without the service running as root only the service user's own processes report it. Each legend entry shows the app's average and peak in the range, and hovering the program name shows its path. Hovering either chart of a pair shows both at the same time. The CPU, Memory and Disk per-app charts need "Record which apps use CPU, memory and disk" in Settings > Data storage. "Network by app" and "GPU by app" sit beside the network and GPU charts, see [Network and GPU by app](#network-and-gpu-by-app) |
| Memory | Where your RAM goes, as a grid and a table. See [Memory](#memory) |
| Processes | Running processes with a name filter, "Show as tree" or "Show as list", and sorting by CPU, Memory, Disk activity (I/O on Windows) or GPU. CPU is the share of the whole PC. A Service column names the Windows service a process hosts. I/O on Windows includes disk, network and device transfers. Right-click a row, or press Shift+F10 or the Menu key, to copy the name, PID or path, open the file location, end the process, or stop or restart its service |
| Temperatures | Temperatures grouped into CPU / motherboard, GPU, Drives and Battery panels; Drives and Battery appear only when your PC reports them |
| Storage | What uses the space on each drive, with actions to clean it up. See [Storage](#storage) |
| Waiting | How much time work spends waiting for the CPU, memory or disk, on Windows and Linux. Each card shows the current value, the 10 second, 1 minute and 5 minute averages and, on Linux, how often all work stalled. On Windows the values are estimates built from Windows performance counters (processor queue, pages read back from disk, disk busy time), and the card lists those counters. Select the info button on a card to read what its value measures. Below each card a chart shows the stored history for the range you pick. When the PC cannot report this, the tab says why |

![Resources, Overview tab](images/resources-live.png)

![Resources, Processes tab with the row menu open](images/resources-processes.png)

![Resources, History tab with the per-app charts](images/resources-history-apps.png)

![Resources, Waiting tab with a card for each kind of wait](images/resources-waiting.png)

![Resources, Memory tab with the grid, legend and table](images/resources-memory.png)

On Windows, CPU temperature comes from the thermal zones your PC firmware reports. This is a coarse board reading rather than the processor die temperature, and it needs no driver. Many desktops report no zone or a fixed value, and the Temperatures tab then shows that no temperature is available. GPU temperature comes from the graphics driver for any vendor that reports it (the same reading Task Manager shows); a GPU whose driver reports none shows as unknown. Drive temperatures come from the storage driver that ships with Windows and are shown for SSD and NVMe drives only; hard disks are never polled so they can still spin down, and virtual disks or some USB enclosures that do not report a temperature are left out. Each drive is read about every 30 seconds.

When the CPU panel has no temperature on Windows, the tab gives the specific reason and, where Arcane Uplink can fix it, one button. **Check again** asks the service to look at the sensor right away and shows the time and result of the check, and a **Details** block lists what was found with a Copy button. See [CPU temperature driver (Windows)](privacy-and-permissions.md#cpu-temperature-driver-windows).

![Resources, Temperatures tab explaining how to enable the CPU temperature](images/pawnio-how-to-enable.png)

### Memory

The Memory tab shows how your RAM is used. A grid of rounded squares fills with colour, and each square stands for the same amount of memory: total RAM divided by the number of squares. A legend above the grid names the seven categories and their colours.

| Category | What it counts |
|---|---|
| Kernel | Memory the operating system itself holds, such as the System, Registry and Memory Compression processes on Windows |
| System | Operating system processes |
| Services | Background services, grouped by service name |
| Apps | Everything you run, grouped by app |
| Shared/unaccounted | Memory that no single process owns, such as pages shared between processes, and the memory of processes not listed in the table |
| Cache/standby | Memory holding data that can be dropped when something else needs it |
| Free | Memory nothing uses |

Hover a square to see its category, size, share of total memory, the number of processes behind it and the three largest contributors. The grid animates as readings change; with Reduced motion on, it updates without animation.

The same grid and legend are available on your desktop as the [Memory grid widget](widgets.md#memory-grid-widget).

The categories add up to your total RAM, so they differ from the "used" figure on the Overview tab. Pages that several processes share are counted once, under Shared/unaccounted, instead of once per process.

The table below lists the same memory by name, largest first, with the columns Name, Category, Memory, % of total and Processes. It shows the 1000 largest processes, and a note says so when more ran. The memory of the rest is counted as Shared/unaccounted. A service too old to report memory shows "Update the service".

### Network and GPU by app

Two more charts on the History tab break use down by app, as stacked bars with the busiest apps and "Other" for the rest.

- **Network by app** shows network traffic per app for the last 14 days. A longer range shows an empty state. It does not depend on the per-app recording setting. A service too old for it shows "Update the service"
- **GPU by app** has a **Utilisation** / **Memory** switch. Utilisation shows GPU use per app. Memory shows dedicated GPU memory summed per app

On Windows, per-app GPU memory can over-report (see Microsoft KB4490156), so the values are scaled down until the apps together do not exceed the adapter's dedicated memory in use. The chart help says so. On Linux, per-app GPU use needs a driver that exposes DRM fdinfo, such as amdgpu or i915. With the proprietary NVIDIA driver the chart shows "Per-app GPU usage is unavailable on this driver".

### Storage

The Storage tab shows each drive with its used and free space. Select a drive's **Scan** button to see what uses its space. Nothing is deleted until you choose a delete action and confirm it.

![Storage tab listing a drive with its used and free space](images/resources-storage-volumes.png)

What a scan counts:

- Size on disk, which is what the space really costs, not the file size. A file with several hard links is counted once
- Links (shortcuts that point elsewhere) and other drives mounted inside the folder are not followed
- OneDrive files that are online-only take no space and are not downloaded
- Network drives are slow and use the network, so the tab says so before scanning them
- Folders the scan could not read are listed under "Folders the scan could not read", and the space they use is "Not accounted for"

NTFS bad-cluster metadata (`$BadClus`) is not listed and does not count toward totals. The first scan after you update the app runs again, because older saved scans are discarded once.

The last scan of each drive is saved so the tab opens quickly; **Scan again** and **Rescan** refresh it. Scans run as an administrator are never saved ("Results from administrator scans are not saved"). See [Where it is stored](privacy-and-permissions.md#where-it-is-stored).

#### Fast scan (Windows)

On internal NTFS drives, **Fast scan with administrator approval** reads the drive's file table directly and finishes much sooner than a normal scan. Windows asks for approval each time (a standard user needs an administrator to type a password), and the results are never saved because they include other users' file names. The result has two extra folders: "NTFS metadata" (the drive's own bookkeeping) and "Unplaced files" (files whose folder could not be worked out).

When fast scan cannot be used, the tab says "Fast scan was not used: <reason>" and scans normally. Reasons include a drive that is not NTFS ("Fast scan needs an NTFS drive"), an external or removable drive ("Fast scan is only used for internal drives"), approval that was cancelled or refused, and a drive that could not be read directly.

#### Views

| View | What it shows |
|---|---|
| Folders | The folder tree with Size on disk and the share of the parent. Filter with "Filter folders by name or location" |
| Largest files | Files of 1 MiB or larger, biggest first, with "Filter files by name or location". The list shows the first 5,000 matches |
| Types | Space by file type. Choose "Show largest files of this type" on a row to list its files |
| Apps | Space attributed to installed apps |
| Services | Space attributed to services |
| Categories | Space grouped into System, Cache, Personal, Containers and similar groups |

![Storage, Folders view after a scan](images/resources-storage-folders.png)

![Storage, Categories view](images/resources-storage-categories.png)

"Not accounted for" is space the drive uses that the scan did not find: folders it could not read, the system's own files and other users' data. To see more of it, use the Windows fast scan, or choose **Measure with administrator rights** on a folder (Windows and Linux).

#### Right-click menu

Right-click a row, or use Shift+F10 or the Menu key. Items depend on the row:

- **Folders and files** - Show in folder, Copy path, Find what is using it, Delete permanently..., Force delete..., How to clean this up (for locations with a cleanup hint), Rescan this folder and Measure with administrator rights
- **Apps** - Open install folder, Show program file, Copy install path, Open uninstall entry, and End, which names the app and its number of processes
- **Services** - Open data folder, Show program file, Copy service name, Stop service, Restart service, Start service and End service process
- **Types** - Show largest files of this type

Items that cannot be used are greyed out with the reason, for example "Windows needs this folder". "Programs may stop working" appears as a warning on items that are allowed. Items that need an administrator show "Needs administrator approval"; see [Actions that change the machine](privacy-and-permissions.md#actions-that-change-the-machine).

![The right-click menu on a Storage folder row](images/storage-context-menu.png)

#### Deleting

Every delete is permanent. Nothing goes to the Recycle Bin or Trash. The dialog always shows "Deleted items don't go to the Recycle Bin and can't be recovered" (Trash on Linux) and asks you to tick "I understand this can't be undone" before **Delete permanently** can be used.

![The delete confirmation dialog for a folder](images/action-confirm-delete.png)

**Force delete...** is for items another program holds open. It lists the programs that have the items open and what each does with them (for example "Has a file open"), and you choose which to end first. "Nothing has these files open" appears when none do. Ending a program needs its own tick ("I understand the risk of ending this program"). On Windows you can also tick "Remove what stays in use at the next restart", which removes the item the next time Windows starts. Its space is not freed until then. A program that only browses a folder is not detected as a holder on Windows.

![The Force delete dialog listing the programs that hold a file open](images/action-force-delete-holders.png)

Some locations are never deleted from Arcane Uplink, such as the Windows component store (WinSxS), the Installer folder, the pagefile, `/usr` and Docker's data. They show a reason instead of an enabled delete item, and **How to clean this up** explains the safe way.

#### Deleted files still in use (Linux)

When a drive is full but folders look small, open the "Deleted files still in use" panel and choose **Check for deleted files still in use**. It lists files that were deleted while a program still has them open. They keep using space until the program closes them or restarts. "Only your own programs were checked" appears until you choose **Include other users' programs**, which asks the service to check every account's programs.

## Software

Tabs:

| Tab | What it shows |
|---|---|
| Inventory | Installed programs and packages, with search by name, publisher or version and a date range |
| Timeline | Installs, updates, removals and failures over time. When crash records can be read, a switch adds application crashes and hangs to the chart |
| Reliability | Crashes, hangs, failed services, unexpected shutdowns, hardware and disk errors and other system problems, newest first, for the last 5 minutes up to 30 days (30 days by default) |

Each tab can export what you see as CSV or JSON.

Double-click an Inventory row, or select it and press Enter, for everything known about the package: sources, scope, install location, install and update dates, size, uninstall command and registry key.

![A package's details dialog](images/software-package-detail.png)

Opening a package from another page, such as an install event in Events, shows its timeline with only that package. A chip above the chart names it; select the chip to show every package again.

![Software, Timeline tab showing one package](images/software-timeline.png)

An update appears as one Updated entry with the old and the new version, not as a Removed entry followed by an Installed one. On Linux, the kernel packages of one family collapse into a single Updated entry. On Windows a removal can show up to about 90 seconds after the program is gone, because the service waits to see whether an installer is replacing it.

The Reliability tab can be filtered by kind (only kinds that occurred in the range are offered) and searched by application, source, message or any detail. Double-click a row, or select it and press Enter, to open every detail the service captured for troubleshooting, such as exception codes, the faulting module, bugcheck codes, exit status or core file paths. The exports flatten the details into one column.

![Software, Reliability tab with a record's details](images/software-reliability.png)

A record's dialog starts with what happened and a summary. When the app has a rule for the failure, a Likely cause section follows: a confidence badge (high only when a specific rule matched specific facts, medium for an inference such as the faulting module, low for general advice), a headline, an explanation and numbered steps to try. It is a suggestion, not a diagnosis. The Search the web button opens your browser on the search provider chosen in Settings with a query built from the application name, error code and module name; hover it to see the exact text.

Under Where to look next, Windows event log records have an Open in Event Viewer button that opens Event Viewer on that event (Windows asks for administrator approval first), and records with a memory dump, report file, core file or executable have a button that shows the file in your file manager; the button is disabled when the file no longer exists. Paths are shown without the `\\?\` prefix Windows sometimes adds. Linux records show a `journalctl` command to copy, plus a `coredumpctl info` command for crashed processes, because there is no journal viewer to open across distributions.

### Right-click menus on Software

Select a row and press Shift+F10 or the Menu key, or right-click it, on the Inventory and Reliability tables, and right-click a row of the Timeline list:

- **Inventory row, and an install row of the Timeline** - Show details, Show in timeline, Open install folder, Search the web, and Copy for the name, version, install path, package key and all details. The Inventory menu also has Uninstall...
- **Uninstall...** - on Windows it opens the app's own uninstaller after you confirm, or Windows Settings when the app has none. The confirmation shows the full path of the program. An uninstaller is offered only for apps installed for everyone or for you, not for another user's apps. On Linux it shows the removal command for the package format, such as `sudo apt remove <name>`, to copy and run in a terminal. Nothing is removed by Arcane Uplink itself.
- **Reliability row, and a crash or hang row of the Timeline** - Show details, Show app timeline (when the application is in the inventory), Open in Event Viewer (Windows event log records), Show the dump, report, core or program file in your file manager, Search the web for the likely cause, Copy details and Copy journal command (Linux journal records). A failed service also offers Restart service, which needs administrator approval.
- **A field in a details dialog** - Copy value, or Copy label and value.

Items that do not apply right now are greyed out with the reason, for example when the install folder is not known, no longer exists or is on the network. A failure to open a folder, Event Viewer or the browser shows a message.

![The right-click menu on an Inventory row](images/software-context-menu.png)

Where the records come from depends on the system. On Windows they come from the Application and System event logs, including hardware errors (WHEA), disk and file system errors, service failures, unexpected shutdowns and bugchecks. On Linux they come from the systemd journal, so the service needs access to it (see [Troubleshooting](troubleshooting.md)). When no source can be read, the tab says why. When a source can be read but nothing happened in the range, it says no problems were recorded.

![Software, Inventory tab](images/software-inventory.png)

## Network

Tabs:

| Tab | What it shows |
|---|---|
| Live | Apps using the network right now, with their speeds. Connections that stop sending data stay listed with an idle time, then are hidden after the delay set in [Settings](settings.md#network) |
| Remote servers | The servers your computer is talking to |
| History | Traffic over time by app, with a table of the servers behind the chart (see [History entries](#history-entries)) |
| Map | Remote servers on a world map, with lines from your home location |
| New apps | Apps that connected to the network for the first time |

Per-app speeds need the Arcane Uplink service. Connections that cannot be matched to a program are grouped under one app called "Unknown process" (see [Troubleshooting](troubleshooting.md#an-app-shows-as-unknown-process)). The Map needs a home location, which you can set from the Map tab or in [Settings](settings.md#network).

![Network, Live tab](images/network-live.png)

![Network, Map tab](images/network-map.png)

### History entries

Below the History chart, "Entries" lists the servers the chart's traffic went to, for the app chosen above the chart.

- The table follows the visible time range. Picking another range, another app or dragging across the chart to zoom reloads it
- Point at a chart point to see that minute: the title changes to "Entries at HH:MM" and the table lists only that minute. Move the pointer off the chart to return to the whole range
- One row per app and server, with the same columns as "Servers on the map" (without live speeds). Click a column heading to sort. The table starts sorted by total data, largest first
- Very busy ranges list the largest servers only, and the heading says "Showing x of N entries"
- Use the filter box to narrow the rows by app, host, IP or country

Choose an app in the **App** box above the chart to show only its traffic. Events opens the same view through Go to Network history, with the app or service already chosen. Press **Reset** next to the box to go back to all apps: it clears the chosen app and the filter box, and keeps the time range. When the chosen app has no traffic in the range, the page says "No traffic recorded for <app> in this range". If the app list cannot be loaded, the page says "App list unavailable" and the chart still works for all apps.

![Network, History tab showing one app](images/network-history-scoped.png)

### Servers on the map

Below the map, "Servers on the map" lists what the map shows, for live traffic or for the time you picked on the timeline.

- One row per app and server, so a server used by two apps appears twice. When the map groups servers into regions, there is one row per region instead
- The heading counts the servers and says how many are not placed. Servers with no known location (local addresses, or no GeoIP database) are not on the map and are not listed
- Click a column heading to sort. The table starts sorted by total data, largest first. Speeds are listed for live traffic only
- Type in the filter to narrow the rows by app, host, IP address or country
- Select a row to ring its dot on the map, or click a dot to select its row. Clicking an empty part of the map clears the selection
- The selection clears when you move to another time or when its server is no longer shown

### New apps

The New apps tab lists the apps and services that connected to the network for the first time in the chosen range, grouped by day, with a chart of how many appeared over time. Drag across the chart to list only that part, and use **Clear selection** to go back. Use the filter box to narrow the list by app or server. Very long lists show the newest entries, and a note says how many are left out.

- When the list cannot be loaded, the tab shows "Could not load new apps" with the reason and a **Retry** button
- When the Network first seen event types are off, the tab says "First-seen events are turned off". Turn them on in **Events > Types**
- Right-click a row, select it and press Shift+F10 or the Menu key, or use the **...** button at the end of the row (tooltip "Row actions") to open the menu described in [Row actions](#row-actions)

![Network, New apps tab with the row menu open](images/network-new-apps-menu.png)

### Row actions

Right-click a row, or select it and press Shift+F10 or the Menu key, to open a menu for the app and server in that row. The menu is available on the History entries, New apps, Live, Remote servers and Map tables, and on a map dot. Use Up and Down to move, Enter to choose, and Esc to close. Items that cannot be used are greyed out with a short reason underneath.

Items for the app come first:

| Item | What it does |
|---|---|
| Show in folder | Shows the app's program in your file manager. Greyed out with "Binary path unknown" or "File no longer exists" |
| Open Services console | Windows only, for apps that run as a Windows service. Opens the Services console; the hint names the service to find |
| Copy service status command | Linux only, for apps that run as a systemd service. Copies `systemctl status <unit>`, quoting a unit name that needs it. When a graphical service manager is installed, an "Open in ..." item opens it |
| Copy path | Copies the program path |
| Copy process name | Copies the app's name |

Items for the remote server follow:

| Item | What it does |
|---|---|
| Look up IP address on (site) | Opens the site chosen in [Settings](settings.md#network). Greyed out with "Private address" for local addresses |
| Search the web for host on (site) | Searches for the host name on the search site chosen in Settings, when the server has a host name |
| Copy IP, Copy host, Copy port, Copy IP:port | Copies that part of the server address |

Then come the items that change what the page shows. In History, **Show only this app** narrows the page to the app; on the other tabs **Show history of this app** opens the History tab on it (greyed out with "This record has no app identity" for records without an app). **Show only this host** narrows the table to that server, on History, New apps and Map. A map dot that stands for a region has its own menu with **Zoom to region** and **Copy region name**.

The last group changes the machine and appears only while the Arcane Uplink service is connected:

- **End process** - ends the running process after you confirm. Greyed out with "Not running" when the process has ended and "System process" for system processes
- **Stop service** - Windows only, for an app that runs as exactly one Windows service. Stops it after you confirm

Both show "Needs administrator approval"; see [Actions that change the machine](privacy-and-permissions.md#actions-that-change-the-machine). Lookup and search items send the address or name to the named site only when you choose them.

![Network, Remote servers tab with the row menu open](images/network-hosts-menu.png)

### Map history

A timeline bar above the map lets you see which servers your computer was talking to in the past.

- The bar shows traffic over the chosen span (1 h, 6 h, 24 h or 7 d) with a band underneath that is darker when more connections were active. Spans longer than the recorded history are unavailable
- Drag the marker, or use the back and forward buttons to move a minute at a time. The map loads when you let go, and the previous map stays visible until the new one arrives
- "Connections shown for" sets how much traffic before the chosen time the map covers: the last minute, 5 minutes (the default), 15 minutes or the last hour
- A banner above the map tells you which time it shows. While you look at the past the map does not update with live traffic. If the agent returns more than 2,000 servers the banner says how many are shown
- Press Live, or drag the marker to the right end, to return to the live map. The Map tab always opens on Live
- Places are shown as they were looked up when recorded, so they need the GeoIP database like the live map does

How far back you can go depends on the "Network connection history kept for" setting in [Settings > Data storage](settings.md#data-storage).

![Network, Map tab panned toward the edge of the world map](images/network-map-edge.png)

## Reachability

Reachability watches servers you choose, called targets. For each target it measures how quickly it replies, how many pings are lost and which route the traffic takes.

Tabs:

| Tab | What it shows |
|---|---|
| Status | The current state of every target |
| Targets | Add, edit, delete and check targets |
| Path & hops | The route to a target, hop by hop, with a path graph. **Route history** lists recorded route changes; its entries start collapsed |
| History | Latency, loss and per-hop history |
| Incidents | Times a target was down, slow or lossy, with an incident report you can save |

A target has a name, a host, a protocol (ICMP, TCP or UDP) and how often to check. It can also run a service check: Website responds (HTTP or HTTPS), Certificate expiry, Name lookup (DNS) or Port is open. TCP and UDP route traces need the Windows Firewall rules the installer adds (see [Privacy and permissions](privacy-and-permissions.md#windows-firewall-rules)). Some protocols are available only with elevated access, and the editor says when a target falls back to ICMP.

### Likely cause

While a target is down or losing pings, the Path & hops tab names the hop most likely to be the cause: a "Likely cause" badge, a red halo on that hop in the path graph and "(blamed)" in the hop table. The hop is chosen by comparing each hop with the ones around it: the first hop where loss or slowness starts and carries on to the destination. A hop that stops replying while later hops answer fine is not blamed, because routers often ignore or rate-limit trace probes (see [Troubleshooting](troubleshooting.md#the-likely-cause-points-at-a-hop-that-replies-fine)). The badge, halo and label disappear when the target recovers.

![Reachability, Path & hops tab with a blamed hop](images/reachability-path.png)

### Hop details

Click a hop in the path graph, or select it in the hop table and press Enter, to open Hop details. It shows the hop's live loss, round-trip time and jitter, whether it is the likely cause and the measured reasons why or why not, the evidence recorded for the incident, and a paged history of past incidents that blamed this hop. Choose Open incident on a history entry to see that incident. Selecting a hop in the table rings it in the graph, and the other way round. The table is the keyboard route to every hop.

![Hop details for the blamed hop](images/reachability-hop-detail.png)

Right-click a hop for Hop details, View history, Copy address, Copy host name and options to look the address up or search the web for it. Dragging the graph pans it, scrolling zooms, and right-clicking empty space resets the view.

### History

The History tab charts round-trip latency and packet loss for the chosen target over 5 minutes to 30 days. Choose a hop under **Per-hop history** to chart that hop alone.

![Reachability, History tab](images/reachability-route-history.png)

### Incidents

The Incidents tab lists times a target was down, slow or lossy:

- Each outage shows "Open" while it lasts and "Resolved after" the outage length once the target recovered
- Pick a target, or All targets, and choose the scope: Incidents, With recoveries or All events. Chips below narrow the list by kind. A note appears when the list is cut at the newest events, so narrow the range or pick a target to see older ones
- Click a row, or move to it with the keyboard and press Enter, to open its details
- Right-click a row for Open details, Go to target path, Copy summary, Save HTML report and Save PDF report
- Export writes the list as CSV or JSON, including the likely cause hop, its operator, the outcome and the duration

![Reachability, Incidents tab](images/reachability-incidents.png)

Incident details show what happened (for example the consecutive failures, or loss against its threshold), how long an outage lasted, the likely cause with the evidence behind it, and for a route change both routes. Incidents recorded before the evidence was kept show "No evidence was recorded for this incident". If the incident is older than the service keeps, the window says so. The same window opens from Events through Go to.

![An incident's details](images/reachability-incident-detail.png)

### Incident reports

Save a report from the Incidents tab or the incident details as HTML or PDF. When it is saved, the notification offers Show in folder, and a failed save has a Retry button. A report contains:

- The facts: target, time, kind and, for an outage, its duration
- The likely cause with the reasons behind it
- A path diagram with a legend, and the hop table
- For a route change, both routes one above the other, and a hop-by-hop table marking which hops changed in words as well as colour. A hop that only moved one position, or did not answer on one side, is not counted as a change, in the report or in Route history

The HTML report uses the colours of your selected theme and switches to print colours when printed. The PDF is always light so it prints well, and keeps only your theme's accent colours.

![A route change report saved as HTML with a dark theme](images/report-html-dark.png)

![The same report saved as HTML with a light theme](images/report-html-light.png)

![The first page of a route change report saved as PDF](images/report-pdf-page1.png)

![Reachability, Status tab](images/reachability-status.png)

## Alerts

Active and past alerts, the rules that raise them, the channels that deliver them and quiet hours. See [Alerts and channels](alerts-and-channels.md).

![Alerts, Active tab](images/alerts-active.png)

## Events

The activity log of what changed on the machine, a timeline chart of events over time and the settings for each event type. See [Events and criticality levels](events-and-criticality.md).

![Events, Log tab](images/events-log.png)

## Widgets

Manage the small windows you can place on your desktop. See [Widgets](widgets.md).

![The Widgets page](images/widgets-page.png)

## Settings

Seven tabs: Appearance, Data storage, Network, Notifications, Service, OS and Updates. Data storage sets how long readings, events, route changes, probe details and network connection history are kept. See [Settings](settings.md).

![Settings, Appearance tab](images/settings-appearance.png)

## About

The app version, the service version, the graphics mode in use, the license, and links to the source code, this documentation and the third-party notices. It also lists the open-source projects Arcane Uplink includes and the DB-IP Lite attribution for IP geolocation.

![The About page](images/about.png)

## Next steps

- [Events and criticality levels](events-and-criticality.md)
- [Settings](settings.md)
