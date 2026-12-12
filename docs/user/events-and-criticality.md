# Events and criticality levels

Audience: people who read the activity log or tune what Arcane Uplink tells them about.

An event is a record that something changed on your machine: a program was installed, an app connected to the network for the first time, a device was plugged in. Events are different from alerts. Events are the activity log. Alerts are problems raised by rules you set up (see [Alerts and channels](alerts-and-channels.md)).

![The Events log](images/events-log.png)

## Criticality levels

Every type of event has one of four criticality levels, from quietest to loudest:

| Level | What happens |
|---|---|
| Log | Saved and listed in the log. It never counts as unread |
| Event | Saved and counted as unread, with no desktop notification |
| Notify | Saved, counted as unread and shown as a desktop notification |
| Alert | Saved, counted as unread and sent to your notification channels |

The Events filter uses the same levels: **All**, **Event and above**, **Notify and above** and **Alerts only**.

An event type set to Alert adds an extra alert. Your own alert rules keep working separately.

Updating from a version with three levels keeps what you chose: types that showed a desktop notification are set to Notify.

New service on the network starts with the same on or off choice and criticality you saved for New app on the network. Events recorded before the split stay as New app on the network; only new events are sorted into apps and services. A Windows program that hosts services, or a Linux program running in a systemd service, counts as a service

## Event types

| Group | Event types |
|---|---|
| Network | New app on the network, New service on the network, High network throughput |
| Installs | Program installed, Program updated, Program removed, Install failed |
| Arcane Uplink | Arcane Uplink update available, Arcane Uplink updated, Arcane Uplink Service Change |
| Devices and hardware | Device connected, Device disconnected, Hardware changed (per hardware type: GPU, disk, network adapter, monitor, memory) |
| System files | System file changed |
| Reachability | Target unreachable |

Arcane Uplink Service Change records what happens to the Arcane Uplink service itself:

- The service started, including when it starts again after an unexpected stop
- The service is stopping or restarting
- The service was paused or resumed
- The privilege mode changed
- The app reported a connection outage of 10 seconds or more after it reconnected
- A part of the service became degraded, for example when its queues fill up, and later recovered. The service waits for the problem to last about 30 seconds before it reports it and about a minute of normal readings before it reports recovery. Nothing is reported as degraded during the first 5 minutes after the service starts or resumes, because parts are still warming up; a part that is fine again by then is not reported at all, and one that is still degraded is reported once, dated from when the problem began. A part that keeps flapping is reported at most once every 30 minutes, and the recovered event says how many times it degraded and for how long. A part that cannot fully work on this computer by design, for example network byte counts on a Linux kernel without eBPF support, or update checks on a system without a certificate store, is never reported as degraded. It shows as "Not supported here" in **Settings > Service**

Most types are on and set to Notify by default. Device connected, Device disconnected, Hardware changed and Arcane Uplink Service Change default to Log (saved, never unread). The new defaults apply to fresh installs; settings you already saved keep their values until you use Reset to default for a type. Target unreachable at Notify can show an event notification next to the notification from your alert rules.

## Read the log

Open **Events** and stay on the **Log** tab.

- Filter by criticality with **Show**, search with "Search events", switch on "Unread only" (the app remembers it), and choose "Clear filters" to reset
- Select an event to open its details
- Right click an event to mark it read or unread. Log events are never unread
- **Mark all as read** marks everything up to the newest event you have seen. Events that arrive later stay unread
- **Load more** pages further back in time
- The unread count appears as a badge on the page and on the [tray icon](tray.md)

Read and unread state is kept per user. Another account on the same machine has its own unread list.

## See events over time

Open the **Timeline** tab for a chart of the events in a time range, one colour per kind of event: Network, Installs, Arcane Uplink, System files, Devices and hardware, and Reachability. The range picker offers 5m, 1h, 24h, 7d (the default) and 30d.

- Drag across the chart to select part of the range. The list below narrows to that selection. **Clear selection** removes it
- Select a legend entry to hide or show one kind of event in the chart and the list
- Events are listed by day, newest first, and include Log level events. Select one to open the same details dialog as the Log tab
- New events inside the range appear without reloading
- The list shows the newest 400 events. When the range holds more than 5,000 events, the timeline loads the newest 5,000 and says so
- **Export** saves every event loaded for the range as CSV or JSON, whatever you have selected or hidden

The Timeline ignores the filters of the Log tab.

## Event details

Selecting an event opens a dialog with the title, the type, the criticality level, when it happened (hover for the UTC time) and whether you have read it. Below that are the summary, extra details and the recorded fields.

![An event detail dialog](images/events-detail.png)

Buttons in the dialog:

- **Copy all** copies the event as text
- **Open directory** and **Copy path** appear for events that involve a file or folder. Open directory is disabled when the path no longer exists
- **Go to ...** opens the related page, such as Software or Reachability, when the event has one
- **Close**

## Choose what is recorded

Open the **Event types** tab to change each type. See [Event types settings](#event-types-settings) below.

![Events, Event types tab](images/events-types.png)

### Event types settings

For each type you can switch it on or off and choose Log, Event, Notify or Alert. "Default: ..." shows the shipped value and **Reset to default** restores it. **Reset all to defaults** restores every type.

Each group is a section you can collapse or expand with its + or - button, and each setting inside a group expands on its own. **Expand all** and **Collapse all** next to the search do every section at once, and the choice is remembered. While you search, the sections with matches stay open.

Extra options:

- **Ignore system processes** is on by default for New app on the network and New service on the network, with one switch for each. While it is on, the first connection of a system process is not recorded. Switch it off to record them. A connection skipped while it was on is not recorded later when you switch it off. **Reset to default** for the type turns it back on
  - Windows: a process running as SYSTEM, Local Service, Network Service or a service account, and the System process. When the account cannot be read, a program in the Windows folder counts as a system process
  - Linux: a process running as root or another system account (user ID below 1000), and kernel threads. Programs you start with `sudo` run as root, so they count too
- **Throughput thresholds (Mbps)** set when High network throughput is recorded. There is one threshold for Combined (an app's upload and download together), one for Inbound and one for Outbound, each with its own switch. The defaults are 1000 for Combined and 500 for Inbound and Outbound, from 1 to 100000. It needs full network monitoring, which requires the Arcane Uplink service or elevated access
- **Excluded apps** under High network throughput lists apps that never raise that event, in any direction. Other apps are still recorded, and the same app still shows up for other types such as New app on the network. An exclusion matches the app itself (its program, plus the service or unit it runs as), so it keeps working after restarts and updates that keep the same program path. Events already in the log stay there; an exclusion only stops new ones, and removing it does not bring back events skipped while it was in place
  - Add an app with **Exclude this app** in the details of one of its High network throughput events. The button then reads **App excluded**, and the app appears in this list. Processes whose program could not be read share one "Unknown process" entry, which cannot be excluded
  - Remove an app with the X on its row. **Reset to default** for High network throughput and **Reset all to defaults** remove every excluded app
- **System files**: the page lists the files and folders that are always watched. You can add more under "Extra files and folders to watch" and exclude some under "Files and folders to ignore". A path with `*` or `?` is a pattern

### Changes that need administrator rights

Any user can turn event types on or off, change criticality, change the throughput thresholds, switch Ignore system processes and add or remove excluded apps. Two changes apply to the whole machine and need administrator rights, because they decide what the service reads and can hide tampering:

- Changing the watched files and folders (extra paths and ignored paths)
- Turning System file changed off or lowering its criticality

On Windows, start Arcane Uplink as administrator ("Run as administrator"), then repeat the change. On Linux, an administrator authorizes the change through polkit.

Your other changes in the same edit are saved. If the administrator-only part is refused, the app puts the paths and the System file changed setting back to their old values and shows a message at the top of the window.

## Next steps

- [Alerts and channels](alerts-and-channels.md)
- [Settings](settings.md): switch desktop notifications on or off
