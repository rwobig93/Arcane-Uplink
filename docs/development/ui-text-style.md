# UI text style guide

Audience: contributors who add or change text that users read in the desktop app, the notifications it shows, or the events and alerts the service stores.

The goal is one voice: plain words, one term per concept, and messages that say what happened and what to do next.

## Capitalisation and spelling

- Sentence case for every label, button, tab, column header, panel title and toast title: "Add rule", "Event types", "Snoozed until".
- Keep proper nouns and acronyms as written: CPU, GPU, DNS, TLS, Windows, Discord.
- US English in visible text: "license", "behavior", "minimizes", "utilization", "authorize".
- Titled groups: any titled block in a dialog or detail view uses the kit `Section` (a bordered block with a darker title bar), with a short noun as the title. Do not put a bare title above field rows.

## Glossary

Use one term per concept.

| Concept | Use | Do not use |
|---|---|---|
| Background program | "the Arcane Uplink service" in sentences; "Service" in the tray and Settings | agent, privileged agent, pillar, collector |
| Desktop mini-windows | "Widgets"; their contents are "items" | "tiles" (stays on Overview only) |
| Activity log vs problems | "Events" is the activity log, "Alerts" are rule-triggered problems | - |
| Event level | "Criticality": "Log", "Event", "Notify", "Alert"; filter "All / Event and above / Notify and above / Alerts only" | Importance, "Log only", Minimum, Event+ |
| Alert importance | "Severity": Info, Warning, Critical | - |
| Monitored destination | "Target", always shown by name | endpoint, raw target id |
| Alert state | "Active" and "Cleared" | Firing, Fired, Resolved, Unsnooze |
| Program using the network | "App" | app_identity, program |
| Software removal | "Removed" | "Uninstalled" mixed with "Removed" |
| Pluggable hardware | "Device connected" and "Device disconnected" | added, removed, plugged in |
| The app's own update | "Arcane Uplink update" | Agent update, Agent version changed |
| Network speed | "Mbps" (bits), "MB/s" (bytes) | Mb/s, Bps, MiB/s unless binary units are meant |
| Disk load | "Disk activity" | I/O busy %, Disk busy, Disk IO |
| Sensitive values | "password" or "access token" by channel type; "credentials" collectively | secret |
| Save verbs | "Save" for every form with a button; status "Saved"; instant toggles have no button | Apply, Applied, Set location |

## Toggles and settings

- A toggle label states what turning it on does, in positive phrasing: "Start Arcane Uplink when I sign in", "Install updates automatically". Put prerequisites in the help line.
- Replace a bare "Enabled" with a specific phrase: "Rule is on", "Channel is on", "Quiet hours are on".
- A setting has a label (what it is) and one help line (effect, default, range).
- Put units in the label in parentheses: "Hide idle connections after (seconds)". Ranges go in the help line or the validation message, not the label.
- Write durations as words in sentences ("5 minutes"). Use "s" and "ms" only in column headers and placeholders.

## Errors

Use the shape `<What happened>. <What to do next>.` Two short sentences, with no Rust or serde text, no ids and no `{:?}` output.

- Action failed: "Could not save the channel. Check the server address and try again."
- Validation: "<Field> must be <rule>." Name the field so the message still makes sense in a summary.
- Connection: "Could not reach the Arcane Uplink service. The main window says how to fix this."

Log the technical detail; show the user the plain version. Good existing examples are `crates/uplink-app/src/features/reachability/client.rs` and `crates/uplink-app/src/features/network/lib/geolocation.rs`.

## Empty states

The title says what is missing ("No events yet"). The description says why or what to do next. Include an action button where one exists.

## No internal identifiers

Never show rule ids, target ids, app ids, channel ids, event kind ids such as `network_first_seen`, Rust Debug names such as `EndpointDown`, or placeholders such as `unresolved:pid`. Look up the name, or fall back to a generic phrase such as "the selected target".

## Meaning without colour

Badges carry text as well as colour. A control that shows only a symbol (a "!" button, an unread count) needs a tooltip or accessible text.

## UI text and service text

Text built in the UI is safe to change. Text built by the service is stored (events, alert history) or sent to channels, so a change only affects new records and old history keeps the old wording. Export column names and values are a file format: change them deliberately.

Stored and wire values do not follow display names. The event criticality levels happen to display with their wire names (`Log`, `Event`, `Notify`, `Alert`), but a display change must not rename the wire or stored values.

## Shared wording

Text that two or more features show lives in `crates/uplink-app/src/copy.rs`: the "needs the service" messages, connection and permission messages, event kind and reachability event labels, criticality level names, "Use my current location" and "Graphics mode".

To add a shared phrase:

1. Search the app for the text to confirm at least two features use it.
2. Add a constant or small function to `copy.rs` and switch the features over to it.
3. If the phrase maps from an enum, add a test that the label is not a Debug name or an id.

Text used by one screen stays next to that screen.
