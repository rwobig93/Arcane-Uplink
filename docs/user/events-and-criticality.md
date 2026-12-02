# Events and importance levels

Audience: people who read the activity log or tune what Arcane Uplink tells them about.

An event is a record that something changed on your machine: a program was installed, an app connected to the network for the first time, a device was plugged in. Events are different from alerts. Events are the activity log. Alerts are problems raised by rules you set up (see [Alerts and channels](alerts-and-channels.md)).

![The Events log](images/events-log.png)

## Importance levels

Every type of event has one of three importance levels:

| Level | What happens |
|---|---|
| Log only | Saved in the log only. It never counts as unread |
| Notify | Saved, counted as unread and shown as a desktop notification |
| Alert | Saved, counted as unread and sent to your notification channels |

The Events filter uses the same levels: **All**, **Notify and above** and **Alerts only**.

An event type set to Alert adds an extra alert. Your own alert rules keep working separately.

## Event types

| Group | Event types |
|---|---|
| Network | New app on the network, High network throughput |
| Installs | Program installed, Program updated, Program removed, Install failed |
| Updates | Arcane Uplink update available, Arcane Uplink updated |
| Devices and hardware | Device connected, Device disconnected, Hardware changed (per hardware type: GPU, disk, network adapter, monitor, memory) |
| System files | System file changed |
| Reachability | Target unreachable |
| Alerts | Alert raised |

Most types are on and set to Notify by default. Device disconnected, Target unreachable and Alert raised default to Log only, because unplugging is routine and your alert rules already notify you about the other two.

## Read the log

Open **Events** and stay on the **Log** tab.

- Filter by importance with **Show**, search with "Search events", switch on "Unread only", and choose "Clear filters" to reset
- Select an event to open its details
- **Mark all as read** marks everything up to the newest event you have seen. Events that arrive later stay unread
- **Load more** pages further back in time
- The unread count appears as a badge on the page and on the [tray icon](tray.md)

Read and unread state is kept per user. Another account on the same machine has its own unread list.

## Event details

Selecting an event opens a dialog with the title, the type, the importance level, when it happened (hover for the UTC time) and whether you have read it. Below that are the summary, extra details and the recorded fields.

![An event detail dialog](images/events-detail.png)

Buttons in the dialog:

- **Copy all** copies the event as text
- **Open directory** and **Copy path** appear for events that involve a file or folder. Open directory is disabled when the path no longer exists
- **Go to ...** opens the related page, such as Installs or Reachability, when the event has one
- **Close**

## Choose what is recorded

Open the **Event types** tab to change each type. See [Event types settings](#event-types-settings) below.

![Events, Event types tab](images/events-types.png)

### Event types settings

For each type you can switch it on or off and choose Log only, Notify or Alert. "Default: ..." shows the shipped value and **Reset to default** restores it. **Reset all to defaults** restores every type.

Extra options:

- **Throughput threshold (Mbps)** sets when High network throughput is recorded: when an app's upload and download together exceed the threshold. The default is 500, from 1 to 100000. It needs full network monitoring, which requires the Arcane Uplink service or elevated access
- **System files**: the page lists the files and folders that are always watched. You can add more under "Extra files and folders to watch" and exclude some under "Files and folders to ignore". A path with `*` or `?` is a pattern

### Changes that need administrator rights

Event settings apply to the whole machine, so some changes need elevation: changing watched paths, turning off event types and lowering their importance. If you try without it, the app puts your old values back and shows a message:

- Windows: close Arcane Uplink and start it again as administrator ("Run as administrator"), then repeat the change
- Linux: the system asks an administrator to authorize the change

Turning types on, raising importance and changing the throughput threshold do not need it.

## Next steps

- [Alerts and channels](alerts-and-channels.md)
- [Settings](settings.md): switch desktop notifications on or off
