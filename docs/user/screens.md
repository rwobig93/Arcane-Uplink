# Screens

Audience: people using Arcane Uplink day to day.

The sidebar on the left switches between pages. Pages that need the Arcane Uplink service show a message such as "Software needs the Arcane Uplink service" while it is not running (see [First run](first-run.md)). Tabs inside a page can be selected with the mouse, or with Tab and Enter, and the Left, Right, Home and End keys move between tabs.

## Overview

A summary of the machine: tiles for CPU, Memory, Disk activity, Disk space, Network and Reachability, plus the Recent alerts and Recent software changes lists. Selecting a tile opens the page behind it. "View all alerts" and "View all software" open the full lists. Choose which disk the tiles measure in [Settings](settings.md#display).

The **Zen** switch at the right of the title row shows each tile on one line, without gauges or sparklines, and lists only the newest alert and the newest software change. The app remembers your choice.

![The Overview page](images/overview.png)

## Resources

Tabs:

| Tab | What it shows |
|---|---|
| Overview | Live CPU, memory, disk, GPU and network readings |
| History | Charts of past readings, for the metrics the service has recorded. Charts and sections with no data in the selected range are hidden. In the CPU cores chart the lines connect, and the tooltip lists the busiest cores first |
| Processes | Running processes with a name filter, "Show as tree" or "Show as list", and sorting by CPU, Memory, Disk activity or GPU |
| Temperatures | Temperatures grouped into CPU / motherboard, GPU, Drives and Battery panels; Drives and Battery appear only when your PC reports them |
| Waiting | Linux only: how much time work spends waiting for CPU, memory or disk, shown when the service reports it |

![Resources, Overview tab](images/resources-live.png)

On Windows, CPU temperature comes from the thermal zones your PC firmware reports. This is a coarse board reading rather than the processor die temperature, and it needs no driver. Many desktops report no zone or a fixed value, and the Temperatures tab then shows that no temperature is available. GPU temperature comes from the graphics driver for any vendor that reports it (the same reading Task Manager shows); a GPU whose driver reports none shows as unknown. Drive temperatures come from the storage driver that ships with Windows and are shown for SSD and NVMe drives only; hard disks are never polled so they can still spin down, and virtual disks or some USB enclosures that do not report a temperature are left out. Each drive is read about every 30 seconds.

When the CPU panel has no temperature on Windows, the tab gives the specific reason and, where Arcane Uplink can fix it, a button. See [CPU temperature driver (Windows)](privacy-and-permissions.md#cpu-temperature-driver-windows).

## Software

Tabs:

| Tab | What it shows |
|---|---|
| Inventory | Installed programs and packages, with search by name, publisher or version and a date range |
| Timeline | Installs, updates, removals and failures over time. When crash records can be read, a switch adds application crashes and hangs to the chart |
| Reliability | Crashes, hangs, failed services, unexpected shutdowns, hardware and disk errors and other system problems, newest first, for the last 5 minutes up to 30 days (30 days by default) |

Each tab can export what you see as CSV or JSON.

The Reliability tab can be filtered by kind (only kinds that occurred in the range are offered) and searched by application, source, message or any detail. Double-click a row, or select it and press Enter, to open every detail the service captured for troubleshooting, such as exception codes, the faulting module, bugcheck codes, exit status or core file paths. The exports flatten the details into one column.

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

Per-app speeds need the Arcane Uplink service. Connections that cannot be matched to a program are grouped under one app called "Unknown process" (see [Troubleshooting](troubleshooting.md#an-app-shows-as-unknown-process)). The Map needs a home location, which you can set from the Map tab or in [Settings](settings.md#location).

![Network, Live tab](images/network-live.png)

![Network, Map tab](images/network-map.png)

### History entries

Below the History chart, "Entries" lists the servers the chart's traffic went to, for the app chosen above the chart.

- The table follows the visible time range. Picking another range, another app or dragging across the chart to zoom reloads it
- Point at a chart point to see that minute: the title changes to "Entries at HH:MM" and the table lists only that minute. Move the pointer off the chart to return to the whole range
- One row per app and server, with the same columns as "Servers on the map" (without live speeds). Click a column heading to sort. The table starts sorted by total data, largest first
- Very busy ranges list the largest servers only, and the heading says "Showing x of N entries"
- Use the filter box to narrow the rows by app, host, IP or country

### Servers on the map

Below the map, "Servers on the map" lists what the map shows, for live traffic or for the time you picked on the timeline.

- One row per app and server, so a server used by two apps appears twice. When the map groups servers into regions, there is one row per region instead
- The heading counts the servers and says how many are not placed. Servers with no known location (local addresses, or no GeoIP database) are not on the map and are not listed
- Click a column heading to sort. The table starts sorted by total data, largest first. Speeds are listed for live traffic only
- Type in the filter to narrow the rows by app, host, IP address or country
- Select a row to ring its dot on the map, or click a dot to select its row. Clicking an empty part of the map clears the selection
- The selection clears when you move to another time or when its server is no longer shown

### Map history

A timeline bar above the map lets you see which servers your computer was talking to in the past.

- The bar shows traffic over the chosen span (1 h, 6 h, 24 h or 7 d) with a band underneath that is darker when more connections were active. Spans longer than the recorded history are unavailable
- Drag the marker, or use the back and forward buttons to move a minute at a time. The map loads when you let go, and the previous map stays visible until the new one arrives
- "Connections shown for" sets how much traffic before the chosen time the map covers: the last minute, 5 minutes (the default), 15 minutes or the last hour
- A banner above the map tells you which time it shows. While you look at the past the map does not update with live traffic. If the agent returns more than 2,000 servers the banner says how many are shown
- Press Live, or drag the marker to the right end, to return to the live map. The Map tab always opens on Live
- Places are shown as they were looked up when recorded, so they need the GeoIP database like the live map does

How far back you can go depends on the "Network connection history kept for" setting in [Settings > Data storage](settings.md#data-storage).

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

![Reachability, Status tab](images/reachability-status.png)

## Alerts

Active and past alerts, the rules that raise them, the channels that deliver them and quiet hours. See [Alerts and channels](alerts-and-channels.md).

## Events

The activity log of what changed on the machine, a timeline chart of events over time and the settings for each event type. See [Events and criticality levels](events-and-criticality.md).

## Widgets

Manage the small windows you can place on your desktop. See [Widgets](widgets.md).

## Settings

Seven tabs: Appearance, Data storage, Network, Notifications, Service, OS and Updates. Data storage sets how long readings, events, route changes, probe details and network connection history are kept. See [Settings](settings.md).

## About

The app version, the service version, the graphics mode in use, the license, and links to the source code, this documentation and the third-party notices. It also lists the open-source projects Arcane Uplink includes and the DB-IP Lite attribution for IP geolocation.

![The About page](images/about.png)

## Next steps

- [Events and criticality levels](events-and-criticality.md)
- [Settings](settings.md)
