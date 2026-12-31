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
| Arcane Uplink | Arcane Uplink update available, Arcane Uplink updated, Arcane Uplink Service Change, Arcane Uplink action |
| Devices and hardware | Device connected, Device disconnected, Hardware changed (per hardware type: GPU, disk, network adapter, monitor, memory) |
| System files | System file changed |
| Reachability | Target unreachable |

Install failed is recorded when a program was installed or updated and the installer reported an error. An installation that fails and changes nothing on the computer raises no event. Look for it on the **Reliability** tab of the Software page

Arcane Uplink Service Change records what happens to the Arcane Uplink service itself:

- The service started, including when it starts again after an unexpected stop
- The service is stopping or restarting
- The service was paused or resumed
- The privilege mode changed
- The app reported a connection outage of 10 seconds or more after it reconnected
- A part of the service became degraded, for example when its queues fill up, and later recovered. The service waits for the problem to last about 30 seconds before it reports it and about a minute of normal readings before it reports recovery. Nothing is reported as degraded during the first 5 minutes after the service starts or resumes, because parts are still warming up; a part that is fine again by then is not reported at all, and one that is still degraded is reported once, dated from when the problem began. A part that keeps flapping is reported at most once every 30 minutes, and the recovered event says how many times it degraded and for how long. A part that cannot fully work on this computer by design, for example network byte counts on a Linux kernel without eBPF support, or update checks on a system without a certificate store, is never reported as degraded. It shows as "Not supported here" in **Settings > Service**

Arcane Uplink action records each finished action that Arcane Uplink carried out for someone with elevated rights, such as ending a process, stopping or starting a service, or deleting a file or folder. There is one event per action, with these fields:

- **Action** and **Outcome** (succeeded, failed or cancelled)
- **Account**, the account that asked for the action
- **Target**, the name of the process, service, file or folder. Only the file or folder name is kept, never its full path, so other users do not learn the paths of private folders
- **Items** and **Data** for actions that touch files
- **Reason** when the action failed
- **Approved through**, how the action was allowed: the Windows administrator prompt, an app running as administrator, the system authentication prompt (Linux) or the system account
- **Requested by (as stated by the app)**, only when the app names a different account than the one that ran the action. Arcane Uplink cannot verify this name

Lookups that change nothing (finding which programs hold a file open, measuring a folder, listing deleted files that are still open) are saved at the Log level at most, so they do not add to the unread count.

Most types are on and set to Notify by default. Arcane Uplink action defaults to Event (saved and unread, no desktop notification). Device connected, Device disconnected, Hardware changed and Arcane Uplink Service Change default to Log (saved, never unread). The new defaults apply to fresh installs; settings you already saved keep their values until you use Reset to default for a type. Target unreachable at Notify can show an event notification next to the notification from your alert rules.

## Read the log

Open **Events** and stay on the **Log** tab.

- Filter by criticality with **Show**, search with "Search events", switch on "Unread only" (the app remembers it), and choose "Clear filters" to reset
- Select an event to open its details
- Right click an event, or select it and press Shift+F10 or the Menu key, to open its menu. Use Up and Down to move, Enter to choose and Esc to close. The same menu opens on rows in the Timeline list. Items that do not apply to the event are left out:
  - **Open details**
  - **Mark as read** or **Mark as unread**. Log events are never unread, so they have no read item
  - **Go to ...** and **Exclude ...**, the same actions as in the details (see [Event details](#event-details)). Exclude opens the pattern dialog described under [Exclude an event](#exclude-an-event)
  - **Copy summary** and **Copy all**
  - **Show in file manager**, for events that involve a file or folder

  ![The right-click menu on an event](images/events-row-menu.png)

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

An Arcane Uplink action event, such as ending a process, records what was done and the result:

![The detail dialog of an Arcane Uplink action event](images/events-action-detail.png)

Buttons in the dialog:

- **Copy all** copies the event as text
- **Show in file manager** (or **Open folder** when the path is a folder) and **Copy path** appear for events that involve a file or folder. The file is selected in your file manager. The path is shown without the Windows `\\?\` prefix, and Show in file manager is disabled, with a tooltip, when the path no longer exists
- **Exclude app Name**, **Exclude service Name**, **Exclude package Name**, **Exclude device Name**, **Exclude target Name**, **Exclude component Name**, **Exclude path Name**, **Exclude release Name**, **Exclude action Name** or **Exclude source Name** opens a dialog where you choose the pattern that stops new events of this type about it. Every event type has one. See [Exclude an event](#exclude-an-event). Long names are shortened on the button; the tooltip shows the full name. Once saved, the button reads **App excluded**, **Service excluded** and so on. If the settings cannot be read, the dialog says "Exclusions unavailable" with the reason
- **Go to ...** opens the page the event is about, narrowed to that item. The button names the destination:

  | Event | Button | Opens |
  |---|---|---|
  | New app, New service, High network throughput | Go to Network history | Network history for that app or service |
  | Program installed, updated, removed, Install failed | Go to Software timeline | Software timeline for that package, around the time of the event |
  | Target unreachable | Go to incident | The incident details of that outage |
  | Arcane Uplink update available | Go to Updates | **Settings > Updates** |
  | Arcane Uplink Service Change | Go to Service settings | **Settings > Service** |
  | Arcane Uplink updated | Go to About | About |
  | Hardware changed, Device connected, Device disconnected | Go to Storage, Resources or Network | The Storage or overview tab of Resources, or Network, matching the hardware type. Monitors and plug-in devices without a hardware type have no button |

  System file changed and Arcane Uplink action have no Go to button; use Show in file manager for files. Go to still opens when the item is gone, for example an uninstalled program or a deleted target, and the page tells you by name that nothing is recorded for it
- **Look up** and **Open** buttons next to some fields: **Open** on a release page address (https only), **Look up** on a remote IP address or host name, and **Search the web** on a host or app name. The lookup button names the site it uses; change the sites in [Settings](settings.md#network). Nothing is sent anywhere until you click
- **Close**

## Choose what is recorded

Open the **Event types** tab to change each type. See [Event types settings](#event-types-settings) below.

![Events, Event types tab](images/events-types.png)

### Event types settings

For each type you can switch it on or off and choose Log, Event, Notify or Alert. "Default: ..." shows the shipped value and **Reset to default** restores it. **Reset all to defaults** restores every type. Neither one removes your exclusions.

Each group is a section you can collapse or expand with its + or - button, and each setting inside a group expands on its own. **Expand all** and **Collapse all** next to the search do every section at once, including the option panels inside each setting, and the choice is remembered. While you search, the sections with matches stay open.

Extra options:

- **Ignore system processes** is on by default for New app on the network and New service on the network, with one switch for each. While it is on, the first connection of a system process is not recorded. Switch it off to record them. A connection skipped while it was on is not recorded later when you switch it off. **Reset to default** for the type turns it back on
  - Windows: a process running as SYSTEM, Local Service, Network Service or a service account, and the System process. When the account cannot be read, a program in the Windows folder counts as a system process
  - Linux: a process running as root or another system account (user ID below 1000), and kernel threads. Programs you start with `sudo` run as root, so they count too
- **Throughput thresholds (Mbps)** set when High network throughput is recorded. There is one threshold for Combined (an app's upload and download together), one for Inbound and one for Outbound, each with its own switch. The defaults are 1000 for Combined and 500 for Inbound and Outbound, from 1 to 100000. It needs full network monitoring, which requires the Arcane Uplink service or elevated access
- **Excluded apps, services, packages, devices, targets, components, paths, releases, actions and sources** list the patterns that decide what a type does not record. Edit them there or add one with **Add pattern**. See [Excluded events](#excluded-events)
- **System files**: the page lists the files and folders that are always watched. You can add more under "Extra files and folders to watch" and exclude some under "Files and folders to ignore". A path with `*` or `?` is a pattern
  - A folder that the Arcane Uplink service has no permission to read is not watched, so new or changed files in it are not reported. The service log names each such folder

### Excluded events

An exclusion tells one event type to skip events about something that matches a pattern, such as one app, one folder or one device. Other events of the type are still recorded, and the same thing still shows up for other event types. Every event type can have its own exclusions, and each exclusion is one pattern.

A pattern is a regular expression (regex) that Arcane Uplink compares with a piece of text about the event. The text depends on the type:

| Event type | The pattern is compared with | Example text |
|---|---|---|
| New app on the network, High network throughput | The program path, followed by `\|` and the service name when the program runs as a service | `C:\Program Files\Acme\1.4.2\acme.exe` |
| New service on the network | The program path, `\|`, then the service name | `/usr/lib/acme/acmed\|acmed.service` |
| Program installed, Program updated, Program removed, Install failed | The install location, or the package name when no location is known | `C:\Program Files\Acme` |
| Device connected, Device disconnected, Hardware changed | The device ID | `USB\VID_046D&PID_C52B\5&2f1b` |
| Target unreachable | The target address | `gateway.example.com` |
| Arcane Uplink Service Change | The name of the part of the service | `Network collector` |
| System file changed | The path of the file or folder | `/etc/hosts` |
| Arcane Uplink update available, Arcane Uplink updated | `arcane-uplink/` and the version | `arcane-uplink/0.5.0` |
| Arcane Uplink action | The action, `/`, then what it acted on | `end_process/acme.exe` |

The comparison finds the pattern anywhere in the text unless the pattern starts with `^` (start of the text) or ends with `$` (end of the text). Some regex shortcuts that cover most needs:

| You want to match | Pattern |
|---|---|
| Every program under one folder | `Acme\\` (on Linux `/opt/acme/`) |
| One exact program, any version folder | `^C:\\Program Files\\Acme\\[^\\/]+\\acme\.exe$` |
| Any program with a given name | `acme\.exe$` |
| Either of two names | `acme\|widget` |
| Ignoring upper and lower case | `(?i)acme` |

Write `\.` for a literal dot and `\\` for a literal backslash. A pattern can be up to 512 bytes, and a pattern that is empty, not valid regex or too complex is refused with a message under the field. A type holds up to 256 exclusions, all types together hold up to 1024, and all patterns together may use up to 64 MiB of memory in the service, which is room for several hundred patterns made from program paths. A change past one of these limits is refused. Event types that the service does not know, which only a newer version reports, take no new exclusions. The preview in the exclude dialog tells you whether the pattern matches the event you started from.

What to expect:

- Events already in the log stay there. An exclusion only changes new ones, and removing it does not bring back events skipped while it was in place
- What happens to an excluded event depends on the setting **When an event is excluded** in [Settings > Notifications](settings.md#notifications): it is recorded quietly at the Log level (the default), or dropped
- An excluded event raises no notification and no alert from its event type, and adds nothing to the unread count
- An exclusion hides the events only. Alert rules you defined in [Alerts and channels](alerts-and-channels.md) are not affected and keep their own exclude patterns
- Processes whose program could not be read share one "Unknown process" entry, which cannot be excluded
- Exclusions saved before patterns existed show an "Exact match" tag. They keep matching the same app, package, device or target until you edit their pattern

### Exclude an event

1. Open **Events** and find an event of the kind you no longer want
2. Right click it and choose **Exclude app Name** (or **Exclude service**, **package**, **device**, **target**, **component**, **path**, **release**, **action** or **source**, depending on the event), or open its details and select the same button. Long names are shortened; the tooltip shows the full name
3. In the **Exclude from events** dialog, check the **Pattern**. It starts with a pattern made from the event: the exact text, with the version folder of a program matched by any version so the exclusion survives an update. Edit it to cover more, for example a whole folder. The dialog shows the text the pattern is compared with and whether it **Matches this event**
4. Choose **Exclude**

The button then reads **App excluded**, **Service excluded** and so on. If the settings cannot be read, the dialog says "Exclusions unavailable" with the reason.


### Edit or remove an exclusion

Open the **Event types** tab. Each type with excludable events has a list titled "Excluded apps", "Excluded services", "Excluded packages", "Excluded devices", "Excluded targets", "Excluded components", "Excluded paths", "Excluded releases", "Excluded actions" or "Excluded sources". A collapsed type shows how many entries it has, for example "2 excluded".

- Edit the pattern in the field on a row to change it. A message under the row says why a pattern is refused
- **Add pattern** adds a row for a pattern you type, without starting from an event
- Select the X on a row to remove it
- **Reset to default** for the type and **Reset all to defaults** keep your exclusions

### Changes that need administrator rights

Any user can turn event types on or off, change criticality, change the throughput thresholds, switch Ignore system processes and add, edit or remove exclusions for any event type except System file changed. Some changes apply to the whole machine and need administrator rights, because they decide what the service reads and can hide tampering:

- Changing the watched files and folders (extra paths and ignored paths)
- Turning System file changed off or lowering its criticality
- Adding, editing or removing an exclusion of System file changed, and changing **When an event is excluded** in Settings while System file changed has exclusions. Excluding system file changes would hide tampering as much as turning the type off

On Windows, start Arcane Uplink as administrator ("Run as administrator"), then repeat the change. On Linux, an administrator authorizes the change through polkit.

Your other changes in the same edit are saved. If the administrator-only part is refused, the app puts the paths, the System file changed setting and its exclusions back to their old values and shows a message at the top of the window.

## Next steps

- [Alerts and channels](alerts-and-channels.md)
- [Settings](settings.md): switch desktop notifications on or off
