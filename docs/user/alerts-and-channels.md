# Alerts and channels

Audience: people who want to be told when something needs attention.

An alert is raised when a rule you set up is triggered. A channel is where the alert is sent. The **Alerts** page has five tabs: Active, History, Rules, Channels and Quiet hours.

![The Alerts page](images/alerts-active.png)

## Quickstart

1. Open **Alerts > Channels** and choose **Add channel**. Pick a type, fill it in and choose **Save channel**. Use **Send test notification** to check it
2. Open the **Rules** tab and choose **Add rule**. Pick a rule type, set when it should alert and tick the channels to notify, then choose **Save rule**
3. When the rule triggers, the alert appears under **Active** and is sent to the channels you picked. It is sent again when the problem ends, unless the alert is a [one-off](#active-and-history-tabs)

A rule needs at least one channel, so add a channel first.

## Active and History tabs

The **Active** tab (with the number of active alerts) lists alerts that are firing now and that nobody has acknowledged, snoozed ones included. The **History** tab holds alerts that have been acknowledged or have cleared, for as long as **Event log kept for** in [Settings](settings.md#data-storage) keeps them (90 days unless you change it). Both show the same columns and share one filter.

Each alert shows its Severity (Info, Warning or Critical), a summary, its Status, when it Started, who acknowledged it and when it is snoozed until. Status is one of:

- **Active**: not yet acknowledged, snoozed or cleared
- **Acknowledged**: someone has acknowledged it, even if it is also snoozed. It moves from Active to History
- **Snoozed**: not acknowledged and silenced for now
- **Cleared**: the alert is over, whatever else was set on it

There are two sorts of alert:

- **Lasting problems** clear by themselves when the problem ends: a resource limit, a bandwidth limit, and a target that stopped responding. While one is active, the same problem does not raise a second alert
- **One-off alerts** report something that happened: an install change, a first network connection, and every other target problem, such as high latency, packet loss, a changed route or a failing hop. They have nothing to clear, so they stay Active until you acknowledge them. Acknowledged or not, they are deleted once they are older than **Event log kept for** in [Settings](settings.md)

A target that stops responding, high latency, packet loss and each other target problem are separate alerts, even for one target. Each has its own wait between alerts, so a latency alert never holds back an outage alert.

Removing a target or turning it off clears its outage alert without sending a cleared message.

Active alerts continue after the service or the computer restarts. A problem that is still there is not notified again, and one that ended in the meantime clears. If you delete a rule, turn it off or change what it watches, its active alerts clear without a notification.

The Active tab lets you act on alerts that are firing now. The History tab is read-only: you can look at acknowledged and cleared alerts and open their details, but not acknowledge or snooze them.

### Filter alerts

Type in the **Filter alerts** box above either list to narrow it. It matches the summary, rule, severity, status, who acknowledged the alert and the values in its details. Choose **Clear filter** to show everything again.

### Pages

Both lists show 25 alerts per page. The footer reads "Showing x-y of N" and has page controls. Changing the filter returns you to page 1.

### Acknowledge and snooze

Active alerts have a checkbox on each row and a select-all checkbox in the header. Ticked rows stay ticked when you change page.

- The header checkbox selects the alerts on the current page
- When more alerts match than fit on the page, a banner says "All 25 alerts on this page are selected." Choose **Select all N matching alerts** in the banner to select every match, on every page. Choose **Clear selection** to undo it
- Changing the filter clears the selection

Actions apply to the selection:

- **Acknowledge (n)** marks the selected alerts as seen. It records you as the person who looked and moves them to History. A lasting problem then stays silent until it clears, and its cleared message is not sent either. If the problem comes back later, you are notified again. Acknowledging a one-off alert only marks that one as handled: the next one still notifies you. If you selected all matching alerts and there are more than 100, it asks "Acknowledge all N matching alerts?" Choose **Confirm** to go ahead or **Cancel** to stop
- **Snooze (n)** opens a dialog where you pick how long to silence the selected alerts: 15 minutes, 1 hour, 4 hours, 24 hours or **Custom**. Custom takes any whole number of minutes, hours or days, up to 14 days. A snooze silences every alert for the same rule, item and problem until the time is up, even if the alert clears and comes back. Those alerts are still recorded. Snoozing high latency on a target does not silence an outage
- **Cancel snooze (n)** replaces Snooze when every selected alert is snoozed, and ends the snooze early

While a large action runs, a progress line such as "Acknowledging all 2000 matching alerts..." shows next to the buttons. If some alerts fail, you get one toast for the whole action, for example "Acknowledged 3 of 5 alerts, 2 failed".

### Alert details

Click a row on the Active or History tab to open the **Alert details** dialog. It has these sections:

- **Timing**: when it started and, once cleared, when it cleared. Duration shows how long it lasted, or how long it has been going so far
- **Rule**: the rule name. Alerts the app raises itself show a built-in title such as "Install failed" or "Hardware changed". If the rule has since been deleted, the name reads "Deleted rule"
- **Acknowledgement**: who acknowledged it and when. It shows the person's name, or "Unknown user" when the name is not known
- **Snooze**: when the snooze ends, while one is active
- **Details**: the values recorded with the alert

Choose **Edit rule** to open the rule that raised it, **Copy** to copy the details, or **Close** (or press Escape) to leave. **Acknowledge** and **Snooze** appear only when you open a firing alert from the Active tab. **Cancel snooze** replaces Snooze when the alert is snoozed.

## Rules tab

A rule watches something and raises an alert when it matches. Rule types:

| Rule type | Alerts when |
|---|---|
| Resource limit | A reading such as CPU total or Disk read goes above or below a limit, for a number of seconds |
| Target problem | A monitored [Reachability](screens.md#reachability) target has a problem. Pick one target or any |
| App network activity | An app connects to the network for the first time, or exceeds a bandwidth limit. Pick one app or any |
| Install change | A program is installed, updated, removed or fails to install, optionally filtered by source (such as winget, MSI, dpkg or Flatpak) and with patterns to skip |

![The rule editor](images/alerts-rule-editor.png)

Settings every rule has:

- **Name**: shown in the rules list, the alert history and notifications
- **Rule is on**: a rule that is off is kept but never checked
- **Severity**: Info, Warning or Critical. It labels the alert and its notifications. It does not change when the rule alerts
- **Wait between alerts (seconds)**: after the rule alerts it waits at least this long before alerting again. 0 means no wait. If a lasting problem ends and comes back during the wait, you are alerted when the wait is over, but only if the problem is still there
- **Notify these channels**

Resource limit rules also have a recovery margin: the value must move this far back inside the limit before the alert clears, which stops rapid on and off alerts. "Must last for (seconds)" is how long the value must stay past the limit before the rule alerts. The editor shows a Preview that describes in plain words when the rule alerts.

## Channels tab

A channel is a destination. Types:

| Channel type | Sends to | Needs |
|---|---|---|
| Desktop notification | Your desktop | Nothing |
| Email | An email address through your mail server | Mail server, port (usually 587), encryption (None, STARTTLS or SSL/TLS), optional username, send from, send to, password |
| Discord | A Discord channel | Discord webhook address |
| Slack | A Slack channel | Slack webhook address |
| ntfy | An ntfy topic | Server address, topic, optional access token |
| Gotify | A Gotify server | Server address, access token |
| Webhook | Any web address, as an HTTP request | Webhook address |

Each channel has a name and a "Channel is on" switch. Enter the password, access token or webhook address in the same dialog; Discord, Slack and webhook channels need it before they can be saved. If storing it fails, the channel is still created and the dialog stays open so you can try the credential again. The list shows whether the credential is Saved or Missing. Credentials can be replaced but are never shown again, not even to you. They are kept by the service: in the Windows Credential Manager on Windows and in a file only the service can read on Linux.

Email, Discord, Slack, ntfy, Gotify and webhook channels send from the service. If the service has no system certificate store (a Linux system without `ca-certificates`), those channels report an error asking you to install the `ca-certificates` package and restart the service. Other features keep running.

Discord, Slack, ntfy, Gotify and webhook channels use the [proxy setting](settings.md#use-a-proxy). They send only to servers on the internet: an address on this computer or your local network is refused. Email is never sent through a proxy.

### Email and encryption

A password is only sent to a mail server over an encrypted connection. With **Encryption** set to None, a channel that has a username and a password is not saved and does not send. The one exception is a mail server on this computer, such as `localhost`.

An Email channel from an earlier version that has a password and no encryption stops sending after the update. The Channels tab shows it as **Failing** with the reason, and so does **Send test notification**. To fix it:

1. Open the channel and set **Encryption** to STARTTLS (usually port 587) or SSL/TLS (usually port 465)
2. If your mail server needs no sign-in, clear the username instead
3. Save the channel, then choose **Send test notification**

### Changing the mail server or account

A saved password belongs to the server and account you entered it for. It is removed when you save a channel after changing the mail server, the port or the username, or after setting **Encryption** to None. Capital letters and a final dot in the server name make no difference, and changes to the name, sender or recipients keep the password.

The dialog tells you before you save. Type the password again there and choose **Save channel**, then **Send test notification**, which is unavailable while such a change is unsaved. A channel with a username and no password does not send: the Channels tab shows the credential as **Missing** and the channel as **Failing**.

An app that is older than the service gives no warning before saving. Enter the password again after you save the channel.

### Changing the ntfy or Gotify server

A saved access token belongs to the server you entered it for. It is removed when you save a channel after changing the host name or the port in **Server address**. Capital letters and a final dot in the host name make no difference, and changes to the path, topic or channel name keep the token.

The dialog tells you before you save. If the new server needs a token, type it there and choose **Save channel**, then **Send test notification**, which is unavailable while such a change is unsaved. Without a token, a Gotify channel does not send and an ntfy channel sends without signing in.

An app that is older than the service gives no warning before saving. Enter the token again after you save the channel.

### Mail server on your local network

A mail server at a local network address, such as 192.168.x.x or 10.x.x.x, is refused unless you switch on **Allow a mail server on my local network** in the channel. It is off by default. A mail server on this computer does not need it.

When such a server, or one on this computer, does not take a message, the error is always the same text and does not repeat the server's answer. Look in the mail server's own log for the cause.

## Quiet hours

Quiet hours stop notifications during a time window each day, using this computer's time. Alerts are still recorded and appear in the app.

1. Open the **Quiet hours** tab and switch on "Quiet hours are on"
2. Enter Start and End as 24-hour `HH:MM`, for example 22:30. If Start is later than End the window runs overnight
3. Choose **Save quiet hours**

If Start and End are the same, no time is quiet.

## Notifications from events

Events at the Notify level show as desktop notifications without any rule, and events at the Alert level go to your channels. Events at the Log and Event levels never show a notification. See [Events and criticality levels](events-and-criticality.md). To turn desktop notifications off, use **Settings > Notifications** ([Settings](settings.md#notifications)).

## Next steps

- [Events and criticality levels](events-and-criticality.md)
- [Tray icon](tray.md)
