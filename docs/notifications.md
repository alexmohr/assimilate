<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Notifications

Assimilate can notify you when backups succeed, fail, or produce warnings. Email, webhooks and browser push need no third-party service. Six messaging services have a channel type of their own, with the message laid out for that service:

| Channel      | Use case                                                                  |
| ------------ | ------------------------------------------------------------------------- |
| **Email**    | SMTP delivery to one or more addresses (STARTTLS, SSL/TLS, or plain)      |
| **Webhook**  | JSON sent by HTTP POST to a URL of your own                               |
| **Web Push** | Browser push notifications via the Web Push protocol (VAPID)              |
| **ntfy**     | Push notifications to a topic on ntfy.sh or your own ntfy server          |
| **Gotify**   | Messages to an application on your own Gotify server                      |
| **Telegram** | Messages from a Telegram bot to a chat, group or channel                  |
| **Pushover** | Push notifications to a Pushover user or delivery group                   |
| **Slack**    | Messages to a Slack channel through an incoming webhook                   |
| **Discord**  | Messages to a Discord channel through a webhook                           |

![Notifications settings](assets/screenshots/notifications.png)

## Supported Events

| Event                               | Triggered when                                                                                                                                                                   |
| ----------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Backup Success                      | A backup completes without errors or warnings                                                                                                                                    |
| Backup Warning                      | A backup completes but borg reported warnings — other than, or in addition to, files changing while they were read                                                               |
| Backup File Changed                 | A backup completes and every warning borg reported was a file changing while it was being read (see [File Change Patterns](file-change-patterns.md))                             |
| Backup Incomplete                   | A backup source [went away during the backup](scheduling.md#when-a-source-goes-away-during-a-backup), so the archive lacks files — sent instead of Backup Warning, whatever else borg warned about |
| Backup Failed                       | A backup fails — including an unreachable agent or repository host [expected to always be online](scheduling.md#hosts-that-are-not-always-online)                                |
| Check Success                       | A repository consistency check or an archive verify passes                                                                                                                       |
| Check Failed                        | A repository consistency check or an archive verify fails                                                                                                                        |
| Agent Connected                     | An agent establishes a WebSocket connection                                                                                                                                      |
| Agent Disconnected                  | An agent drops its WebSocket connection                                                                                                                                          |
| Schedule Auto Disabled              | The scheduler disables a schedule after it reaches its [missed backup threshold](scheduling.md#missed-backup-threshold)                                                          |
| Backup Skipped (Agent Offline)      | A scheduled backup could not be started because its agent was offline, and that agent is marked as not always online                                                             |
| Backup Skipped (Repository Offline) | A backup failed and the host holding its repository is not answering SSH, for a repository marked as not always online (sent instead of Backup Failed)                           |
| Backup Catch Up Abandoned           | A backup missed by a host marked as not always online is dropped, because the host did not come back within its [give-up window](scheduling.md#hosts-that-are-not-always-online) |
| Backup Skipped (Dependency Offline) | A scheduled backup was skipped because a [dependency host](dependency-hosts.md) it needs, marked as not always online, did not answer. A dependency that should always be there and does not answer is a **Backup Failed** instead |
| Backup Waiting for Host             | A scheduled backup target was skipped, to be caught up later, because its schedule is set to [wait for a machine](power-management.md#waiting-for-a-machine) — a repository host or a dependency — that did not answer |
| Archives Vanished                   | Something was deleted from an [append-only repository](append-only.md#when-archives-vanish) that Assimilate did not delete, or an archive there is named like a schedule's although [no backup run wrote it](append-only.md#when-an-archive-has-no-backup-run). Sent once for each finding, as soon as it is noticed |
| Canary Failed                       | The [canary check](scheduling.md#canary-check) of the archive a backup just wrote failed, so the archive may not restore. The run itself ends as a warning |
| Restore Test Failed                 | A [restore test](restore-tests.md) could not get every sampled file back from an archive as it was backed up |
| Offsite Copy Failed                 | An [offsite copy](offsite-copies.md) of a repository failed, or stopped because the repository lost data. Also a [copy to another repository](offsite-copies.md#copies-in-another-repository) that left archives out |
| Offsite Copy Behind                 | An [offsite copy](offsite-copies.md) got older than its **Alert when behind** setting. Sent once until a copy succeeds. The same goes for a copy to another repository |
| Archive Deletion Requested          | Somebody asked to delete an archive of an append-only repository, or to delete it [without waiting](append-only.md#deleting-archives). Says who, and until when it can be kept |

**Archive Deletion Requested** is only sent for append-only repositories. When you upgrade, every channel with a **Backup Failed** or **Check Failed** rule gets a matching rule for it.

A verify goes out as **Check Success** or **Check Failed**, so a channel that follows checks needs no change to hear of it. The message is titled **Verify succeeded** or **Verify failed**, and a failure names the host whose newest archive was verified, the repository and borg's error. A webhook tells it from a check by the `event_label` field in its payload, which checks do not have.

**Offsite Copy Failed** and **Offsite Copy Behind** are only sent for repositories that have an offsite copy or are copied to another repository. When you upgrade, every channel with a **Backup Failed** rule gets matching rules for both.

**Canary Failed** is as urgent as a failed backup: when you upgrade, every channel with a **Backup Failed** rule gets a matching **Canary Failed** rule. A run whose only problem is its canary sends **Canary Failed** alone; one that also warned about something else sends its warning event too. A host whose agent is older than the server still reports the backup itself as a **Backup Success** first.

**Restore Test Failed** is set up like that too: when you upgrade, every channel with a **Backup Failed** rule gets a matching rule.

**Archives Vanished** used to be reported as **Check Failed**: when you upgrade, every channel with a **Check Failed** rule gets a matching **Archives Vanished** rule. Its link leads to the repository's append-only settings, where the deletes can be [undone](append-only.md#undoing-deletes) or accepted.

When a run finds several of its hosts offline, there is one notification and one [Activity Log](activity.md) entry for each of them, however many repositories the host writes to. The run still counts as a single miss toward the [missed backup threshold](scheduling.md#missed-backup-threshold).

**Backup Skipped (Dependency Offline)** and **Backup Waiting for Host** are off by default on every existing channel: switch them on where you want to hear about them. **Backup Waiting for Host** is kept apart from the two *Skipped* events, which mean the machine itself is marked as not always online, so a wait a schedule chose can be routed — or left quiet — on its own.

**Backup File Changed** and **Backup Catch Up Abandoned** used to go out as **Backup Warning** and **Backup Failed** respectively. They now have toggles of their own so a channel can, say, alert on real warnings without hearing about every log file that was written to mid-backup. When you upgrade, every channel that had a **Backup Warning** rule gets a matching **Backup File Changed** rule, and every channel with a **Backup Failed** rule gets a matching **Backup Catch Up Abandoned** rule, so nothing goes quiet until you switch it off.

**Backup Incomplete** used to go out as **Backup Warning** too. When you upgrade, every channel that had a **Backup Warning** rule is given a matching **Backup Incomplete** rule.

## Channels

Navigate to **Notifications** in the sidebar to manage channels. The page has two tabs: **Channels**, with a count, and **History**.

### Adding a channel

Click **New** to open the new-channel wizard on its own page (`/notifications/new`). A numbered rail lists its steps, the foot of each step says what it still needs, and **Create channel** is offered on the last step only:

![New channel wizard, Delivery step](assets/screenshots/notifications-wizard-step1.png)

1. **Delivery** — the channel's type (one of those in the table above), its name, and where it delivers; the fields for each type are described below.
2. **Events** — which events the channel is told about (see [Supported Events](#supported-events)).
3. **Scope** — the repositories, hosts and schedules it is limited to (see [Channel Scope](#channel-scope)).
4. **Link** — where its notifications lead (see [Where a channel links to](#where-a-channel-links-to)).
5. **Review** — a summary of every step, each with an **Edit** link back to it.

### The channel list

The **Channels** tab lists every channel as one row in a single panel. Each row has these columns:

| Column            | Shows                                                                                                                                |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------------------ |
| **Channel**       | A dot for the last delivery's outcome, the channel's name, its type, and where it delivers: the first recipient of an email channel, only the host name of a webhook URL, the server and topic of ntfy, the server of Gotify, or the chat ID of Telegram |
| **Events**        | How many event types the channel is subscribed to, e.g. `9 of 21 events`                                                             |
| **Scope**         | `All`, or what the channel is narrowed to, e.g. `2 repos, 1 host` — see [Channel Scope](#channel-scope)                              |
| **Last delivery** | The newest delivery in the loaded history: `Sent 1d ago`, `Failed 2h ago` with a short error in red, or `Nothing sent yet`           |
| **State**         | **Paused** for a channel that sends nothing until it is resumed; empty for a channel that is on                                      |

A row never shows a webhook's path, query string, credentials or header values, or a messaging service's token or webhook URL, since any of them can carry a token.

A row has no buttons of its own: click it to open the [channel's page](#the-channel-page).

When a channel has failed deliveries in the recent history, a red notice above the list names it, for example **Ops Webhook failed 2 of its last 7 deliveries**, with its last error. Click **View history** to open that channel's page at its **Delivery history**. A failing channel is also listed first.

On a phone each row stacks into short lines: the name and type, then the events and scope, then the last delivery.

### The channel page

Each channel has a page of its own. Its header names the channel, with its type, whether it is **On** or **Paused**, how many events it follows, its scope and its last delivery. The header's **...** menu holds **Send test** (see [Testing](#testing)), **Pause channel** / **Resume channel**, and **Delete channel**, which removes the channel and its rules after a confirmation.

Below the header, the channel's settings are collapsible sections stacked in one card; several can be open at once, and the open one is kept in the URL (`?section=events`):

| Section | Contents |
|---------|----------|
| **Delivery** | The name, type and delivery settings. Click **Edit** to change them, then **Save** |
| **Events** | One switch per event; each applies at once |
| **Scope** | The repositories, hosts and schedules the channel is limited to; each change applies at once |
| **Link** | Where its notifications lead; **Edit** to change it |
| **Content** | The title and message templates, see [Custom Content](#custom-content) |
| **Summary report** | When the channel sends its [summary report](#summary-report), with a preview; not offered for web push and Pushover |
| **Delivery history** | This channel's recent deliveries, see [Delivery History](#delivery-history) |

### Email (SMTP)

Configure your SMTP server details:

- **SMTP Host** — e.g. `smtp.gmail.com`, `mail.example.com`
- **SMTP Port** — 587 (STARTTLS), 465 (SSL/TLS), or 25 (plain)
- **Security** — STARTTLS (recommended), SSL/TLS, or None
- **SMTP User / Password** — credentials for authentication
- **From Address** — the sender address
- **To Addresses** — comma-separated list of recipients

#### Stored SMTP password

The SMTP password is encrypted at rest with AES-256-GCM, the same way as
[repository passphrases](security.md#passphrase-encryption), and is decrypted only at
the moment Assimilate logs in to your SMTP server. It is never sent back: the API and the
channel's **Delivery** section only show whether a password is saved.

![Editing an email channel with a saved SMTP password](assets/screenshots/notification-edit-email.png)

When you edit an email channel's **Delivery** section, the password field starts empty with the hint **Saved -
leave blank to keep it**:

- Leave it empty to keep the saved password. **Test Connection** and **Save** both check
  the login with the saved password.
- Type a new password to replace it.
- If you change the **SMTP host**, the **Port** or the **Security** mode, type the password
  again. Assimilate does not send a saved password to a different server (or a different
  port on the same server) than the one it was entered for, and does not send it with
  weaker transport security than it was entered with.

!!! note "Upgrading"
    Older versions stored the SMTP password in plaintext in the channel's configuration.
    The first time the server starts after the upgrade, it encrypts every such password
    and removes the plaintext copy. You don't need to re-enter anything.

The default subject identifies the event and host (e.g. `Backup failed: web-server-01`);
the body is a plain-text summary with the repository, schedule (and its next scheduled
run), archive, duration, size, files processed, any warnings, the error message on a
failure, and -- when [`public_url`](#activity-log-deep-links) is configured -- a link to
the exact run in the Activity Log. On a successful backup, a `Dedup:` line always shows the
deduplicated ("new data") size, e.g. `Dedup:       500.0 MiB` -- see
[Custom Content](#custom-content) to change what's included.

### Webhook

Send a JSON POST request to any URL when events fire:

- **URL** — the endpoint to POST to (e.g. `https://hooks.example.com/backups`). For Slack and Discord use their own [channel types](#messaging-services): they don't accept this JSON
- **Headers** — optional name/value pairs sent with every request (e.g. `Authorization`
  with the value `Bearer ...`). Click **+ Add header** for each one.

The URL must resolve to a public address. A webhook to a private, loopback, link-local or
carrier-grade NAT address (including a Tailscale address in `100.64.0.0/10`) fails to
deliver, and redirects are not followed. See
[Outbound notification requests](security.md#outbound-notification-requests) for every
blocked range.

The webhook must accept the connection within 5 seconds and answer within 15 seconds.
An endpoint that is slower, or that accepts the connection and never answers, fails the
delivery with a timeout error instead of holding it open.

#### Stored header values

Every header value is treated as a secret, because it is usually an API token. Header
values are encrypted at rest with AES-256-GCM, the same way as
[repository passphrases](security.md#passphrase-encryption), and are decrypted only at the
moment Assimilate sends the webhook request. They are never sent back: the API and the
channel's **Delivery** section only show each header's name.

![Editing a webhook channel with a saved webhook header](assets/screenshots/notification-edit-webhook.png)

When you edit a webhook channel's **Delivery** section, each saved header is listed by name, with its value field
empty and the hint **Saved - leave blank to keep it**:

- Leave a value empty to keep the saved value.
- Type a new value to replace it.
- Remove a header with its delete button, or add another with **+ Add header**.
- If you change the **URL** to a different host (or a different scheme or port), type every
  saved value again. Assimilate does not send a saved header to a different server than the
  one it was entered for. The form names the headers it needs before you save. Changing
  only the path keeps the saved values.

!!! note "Upgrading"
    Older versions stored header values in plaintext in the channel's configuration. The
    first time the server starts after the upgrade, it encrypts every such value and removes
    the plaintext copy. You don't need to re-enter anything.

The payload is a JSON object. Fields that don't apply to a given event (for example
`duration_secs` on an `agent_connected` event) are `null`:

```json
{
  "event_type": "backup_failed",
  "hostname": "web-server-01",
  "repo_name": "daily-backup",
  "status": "failed",
  "error_message": "Repository lock could not be acquired",
  "timestamp": "2026-01-15T03:00:12Z",
  "schedule_id": 4,
  "schedule_name": "Nightly Server Backup",
  "archive_name": null,
  "run_id": "8f2e1a3c-6b7a-4e9a-9c2b-8f6a2e0b1c9d",
  "duration_secs": 10,
  "original_size": null,
  "compressed_size": null,
  "deduplicated_size": null,
  "files_processed": null,
  "warnings": [],
  "next_run_at": "2026-01-16T03:00:00Z",
  "activity_url": "https://backups.example.com/activity?category=backup&run_id=8f2e1a3c-6b7a-4e9a-9c2b-8f6a2e0b1c9d"
}
```

`activity_url` is only present when the [`public_url` system setting](configuration.md#system-settings)
is configured -- see [Activity Log Deep Links](#activity-log-deep-links) below. The raw
payload also carries a rendered `title` and `message` string alongside these fields, from
this channel's [content template](#custom-content) -- every channel gets one from the
moment it's created, so these fields are always present.

### Web Push (Browser Notifications)

Browser push notifications appear even when the Assimilate tab is closed. They use the [Web Push protocol](https://www.rfc-editor.org/rfc/rfc8030) with VAPID authentication — no Firebase or external push services needed.

When you create your first Web Push channel, the browser will prompt you to allow notifications. No separate subscription step is required.

Each browser subscription belongs to the user who signed it up. If someone else signs in on the same browser, the subscription stays with its first user until the new user creates a Web Push channel or sends one a test, which replaces the browser's subscription with a new one of their own. The first user then no longer gets push notifications in that browser, until they do the same.

Tapping a push notification opens the app to the most relevant page: a backup
failure/warning opens the [Activity Log](#activity-log-deep-links) filtered to that run (or
the host, if the exact run isn't known), a schedule auto-disabled or backup-skipped event
opens that schedule, a repository check failure opens the affected host's overview (checks
aren't recorded in the Activity Log, so there's no run detail to link to), and everything
else opens the affected host or repository.

When a user has several subscribed browsers or devices, the push goes to all of them at
once. Each push service gets the same limits as a webhook (5 seconds to connect, 15 seconds
to answer), so a push service that stalls times out without delaying the user's other
devices. The delivery counts as sent if any device's push service accepted it.

### Messaging services

ntfy, Gotify, Telegram, Pushover, Slack and Discord each have a channel type of their own. Every message has a title, a text and, where [there is one](#activity-log-deep-links), a link back to Assimilate. Each service needs these settings:

| Service | Settings | Secret |
|---------|----------|--------|
| **ntfy** | **Server** (`https://ntfy.sh` or your own), **Topic**, **Priority** (Min to Urgent), **Tags** (optional, comma-separated) | **Access token**, only for a topic that needs one |
| **Gotify** | **Server**, with its path if it is served below one, and **Priority** (0 to 10) | **App token** of an application on the server's **Apps** page |
| **Telegram** | **Chat ID**: a number, or `@` and the name of a public channel | **Bot token** from [@BotFather](https://t.me/BotFather) |
| **Pushover** | **User key**, or the key of a delivery group | **App token** of the application you registered with Pushover |
| **Slack** | None | **Webhook URL** of an [incoming webhook](https://api.slack.com/messaging/webhooks) |
| **Discord** | None | **Webhook URL**, from **Integrations → Webhooks** in the settings of the Discord channel |

- The priority and tags apply to every message of the channel. For a louder alert on failures, create a second channel with a higher priority and switch on only those events.
- Add the Telegram bot to the group or channel first, or start a chat with it. A bot cannot write to someone who never wrote to it.
- On a public ntfy server a topic without access control is readable by anyone who knows its name. Choose one that is hard to guess, or protect it and enter a token.
- A Slack message is made of Block Kit blocks. A Discord message is an embed whose colour shows how serious the event is, and it never mentions anyone.
- A text longer than the service accepts is cut and ends in `…`. Messages can be 4,096 bytes for ntfy, 4,096 characters for Telegram and Discord, 3,000 for Slack and 1,024 for Pushover. Assimilate cuts a Gotify message at 10,000.
- Formatting characters in host names, paths and error messages are shown as they are, not read as formatting.

An ntfy or Gotify server may be on your own network: private addresses such as `192.168.1.20` and Tailscale addresses work, over `http://` too. An address of the Assimilate server itself (`localhost`, `127.0.0.1`) does not. If both run on one machine, use its network address, or the container name if they share a Docker network. Everything else about a [webhook](#webhook)'s address checks and its time limits applies here too. See [Outbound notification requests](security.md#outbound-notification-requests).

#### Stored tokens and webhook URLs

The secret in the last column is encrypted at rest with AES-256-GCM, like an [SMTP password](#stored-smtp-password), and is decrypted only to send a message. It is never sent back: the channel's **Delivery** section only shows whether one is saved. If the service refuses a message, its explanation is kept in the [delivery history](#delivery-history) with the secret taken out.

![Editing an ntfy channel with a saved access token](assets/screenshots/notification-edit-ntfy.png)

When you edit the channel:

- Leave the field empty to keep the saved secret, or type a new one to replace it.
- If you change the scheme, host or port of an ntfy or Gotify server, enter the token again. A saved token is never sent to another server than the one it was entered for.
- To use an ntfy topic without its saved token, tick **Remove the saved token**.

## Custom Content

Every channel has its own **Title** and **Message** template, in the **Content** section of
the channel's page -- editing it never affects any other channel, and there's
no separate toggle to switch on: the fields are always there, pre-filled with Assimilate's
default content, ready to edit. Email and webhook channels start with the multi-line summary
described above; Web Push channels and [messaging services](#messaging-services) start with
a much shorter one-line default (host, repository and error message) instead, since a push
notification or a chat has no room for a multi-line body.

Write plain text mixed with `{{placeholder}}` tokens:

| Placeholder           | Value                                               |
| --------------------- | --------------------------------------------------- |
| `{{event}}`           | Human-readable event label, e.g. `Backup succeeded` |
| `{{host}}`            | Hostname                                            |
| `{{repository}}`      | Repository name                                     |
| `{{status}}`          | Raw status string                                   |
| `{{schedule}}`        | Schedule name                                       |
| `{{next_run}}`        | Next scheduled run                                  |
| `{{archive}}`         | Archive name                                        |
| `{{duration}}`        | Duration, e.g. `4m 32s`                             |
| `{{original_size}}`   | Uncompressed size, e.g. `10.0 GiB`                  |
| `{{compressed_size}}` | Compressed size, e.g. `2.0 GiB`                     |
| `{{dedup_size}}`      | Deduplicated ("new data") size, e.g. `500.0 MiB`    |
| `{{files}}`           | Files processed                                     |
| `{{time}}`            | Event timestamp                                     |
| `{{warnings}}`        | Warning messages, one per line                      |
| `{{error}}`           | Error message                                       |
| `{{activity_url}}`    | Activity Log deep link, when configured             |

A placeholder the current event doesn't carry (e.g. `{{dedup_size}}` on a `check_failed`
event) renders as an empty string; an unrecognized `{{...}}` token is left as-is, so a typo
stays visible in the delivered notification instead of silently disappearing. The **Live
preview** below the fields renders the template against a sample event -- switch it between
Backup succeeded/warning/failed and Agent connected to see how the template holds up when a
field is missing. The server renders the preview with the same code it uses to deliver, so it
shows exactly what the channel will send. **Reset to default content** restores the built-in title and message.

Email uses the template as its subject and body; a webhook channel adds it to the JSON
payload as `title`/`message` fields alongside the raw event data; a Web Push channel uses it
as the browser notification's title and body; a messaging service shows them as the message's
title and text.

## Activity Log Deep Links

A backup **failure or warning** notification links to the [Activity Log](activity.md) so you
can go straight from the alert to the full run detail (duration, size, warnings, and the
exact error). Web Push notifications build this link automatically -- as precisely as
`run_id` allows, or by host otherwise -- since the browser resolves it against its own
origin. Repository check failures don't get this link: a check run isn't persisted anywhere
the Activity Log reads from, so those notifications link to the host overview instead.

Email, webhook and messaging service notifications are delivered outside the browser, so they need to know the
server's externally-reachable address to build a clickable link. Set it once in the
**Public URL** field under **System → Settings** (the `public_url`
[system setting](configuration.md#system-settings)) -- for example
`https://backups.example.com`. Only the scheme, host and port are kept. The same setting
can be changed through the API:

```bash
curl -s -X PUT http://localhost:8080/api/system/settings \
  -H "cookie: session=<admin-session>" \
  -H "content-type: application/json" \
  -d '{"retention_days": 7, "public_url": "https://backups.example.com"}'
```

Until `public_url` is configured, those notifications omit the link (everything
else in this page still applies) -- Web Push is unaffected either way.

### Where a channel links to

Each channel chooses where its notifications lead, on the **Link** step of the new-channel
wizard or in the **Link** section of the channel's page:

| Link | Leads to |
|------|----------|
| **Where the event happened** (the default) | As described above: a failed or warned backup's run in the Activity Log, anything else its schedule, agent or repository |
| **Activity log** | The Activity Log, filtered to the event |
| **Agent**, **Schedule**, **Repository** | That page of the agent, schedule or repository the event is about; an event that names none of them falls back to where the event happened |
| **Dashboard** | The dashboard |
| **Your own address** | A fixed `http://` or `https://` address, such as a status page or a ticket queue; it needs no `public_url` |
| **No link** | Nothing: emails, webhooks and messaging services carry no link, and a push notification opens Assimilate's start page |

The link is the one an email shows at its foot, the `activity_url` of a webhook payload (the
payload also carries it as `link_url`, relative for a page of Assimilate), the link of a
messaging service's message and the page a push notification opens.

## Channel Scope

By default, a channel fires for **all** events system-wide. You can restrict a channel to specific repositories, hosts, or schedules. The **Scope** column of the channel list shows the current restriction.

- Set it on the wizard's **Scope** step, or in the **Scope** section of the channel's page.
- Tick one or more **Repositories**, **Agents**, or **Schedules** to narrow the channel's scope.
- Only events matching the selected scope will be delivered through that channel.
- Leaving a scope category empty means "all" — no filtering for that dimension.

!!! tip
    Scope is set per channel, not per rule. If you need different scoping for different event types, create separate channels.

### Example

A webhook channel scoped to the repository **server-backup** and the agent **web-01** will only fire when backup events occur for that specific agent/repository combination. Agent connect/disconnect events will still fire if the agent matches the agent scope.

## Rules

Each channel has one **rule** per event type it is told about. The wizard's **Events** step and the **Events** section of the channel's page switch them on and off.

Through the API, a rule can also be scoped to a specific **repository** (`repo_id`) or **agent** (`agent_id`), so only events about it trigger the rule. If no scope is set on a rule, the rule matches all events of its type (subject to channel-level scope).

- A rule scoped to a repository fires only for events that name that repository; one scoped to an agent fires only for events that name that agent. A rule scoped to both needs both to match.
- An event that names no repository or no agent does **not** fire a rule scoped to one. A **Check Failed** or **Archives Vanished** alert about an [append-only repository](append-only.md#maintenance), for example, names the repository but no agent, so it fires a rule scoped to that repository and no rule scoped to an agent. This is stricter than [channel scope](#channel-scope), which lets such events through: a rule asks for events *about* a repository or agent, and an event about none is not.
- A channel with several rules for the same event type is delivered to once if any of them matches.

## Summary Report

A channel can send one message a day, or one a week, that sums up how backups are doing. It is off until you switch it on for a channel, and it works beside the channel's events: a channel can send the report, events, or both.

![Summary report section of a channel's page](assets/screenshots/notification-summary-report.png)

Open the **Summary report** section of the channel's page and click **Edit**:

| Setting | Meaning |
|---------|---------|
| **Frequency** | **Off** (the default), **Daily** or **Weekly** |
| **Day** | The day a weekly report is sent on |
| **Time** | The time of day it is sent, in the server's timezone (`timezone` in the [system settings](configuration.md)), like every schedule. On the days the clocks change it is still sent once |

**Preview** shows the report as it would look now, and **Send now** sends that one to the channel. Both use the saved settings and work while the report is off. Like a test, a report sent this way is not listed in the delivery history, and the next scheduled one is sent as usual.

![A summary report as an email](assets/screenshots/summary-report-email.png)

### What it contains

A daily report covers the time since the same time the day before, a weekly one the week before:

| Section | Contents | Each line links to |
|---------|----------|--------------------|
| **Backups** | How many backups ran, succeeded and failed. Failed ones and those with warnings are listed, once per schedule, host and repository | The latest of those runs in the Activity Log |
| **Overdue** | Backups that did not succeed when their schedule expected it, or never have, by the same rule as the dashboard | The schedule |
| **Quotas** | Repositories over the warning or critical threshold of their [quota](quotas.md) | The repository |
| **Storage** | How much space the repositories take and by how much each grew or shrank | The repository |
| **Agents** | Agents that are offline, and when each was last seen | The agent |
| **Checks** | How many repository checks and archive verifications ran, plus the [maintenance runs](append-only.md#maintenance) of append-only repositories, and which failed | The schedule, or the repository |

Overdue backups, quotas and agents are told as they are when the report is sent; the rest is about the period. A failed [canary check](scheduling.md#canary-check) shows up as a backup with warnings. Check and verification results are kept for 90 days, starting with the version that added the report.

The links need the `public_url` setting, as described under [Activity Log Deep Links](#activity-log-deep-links). A channel whose **Link** is set to **No link** sends a report without any, and one with an address of its own uses that for the link at the foot of the report.

An email lists up to 20 lines per section and a message to a messaging service up to 5, or fewer when they would not fit; the rest are counted. The channel's own [title and message templates](#custom-content) are for events and do not change the report.

### Which channels can send it

Email, webhook, ntfy, Gotify, Telegram, Slack and Discord. An email has an HTML and a plain text version. A webhook receives the usual payload with the `event_type` `summary_report`, the headline as `title`, the whole text as `message`, what needs a look as `warnings`, and as `status` `success`, `warning` or `failed`.

Web push and Pushover are left out: a push notification shows a line or two, and Pushover cuts a message at 1024 characters.

### Who sees what

An email address or a chat is not a user of Assimilate, so it has no permissions of its own. What a report may name is decided by the [channel scope](#channel-scope), which only an admin can set. Before you point a channel at people who should not know about every host, limit its scope.

The report applies the scope more strictly than events do, and leaves out whatever is not known to be inside it:

- A backup or a check has to match every category the scope lists. A backup started by hand belongs to no schedule, so a channel limited to schedules does not report it.
- A repository or a host on its own (its quota, growth or connection) also has to be tied to the rest of the scope by a schedule. A channel limited to one repository, for example, only reports the hosts that a schedule backs up to it.
- The counts cover only what is in scope too.

### When the server was down

If the server is not running when a report is due, it sends one report a few minutes after it starts, covering everything since the last one. It never sends one per missed day, and restarting it does not send a report again. Pausing the channel, or changing the report's schedule, starts afresh: the next report is the next one on the schedule.

A report that cannot be delivered is marked failed in the [delivery history](#delivery-history) with the reason and is not tried again, like any other notification.

## VAPID Keys (Web Push)

Web Push requires a VAPID key pair for authenticating push messages. Assimilate **auto-generates** a VAPID key pair on first startup and stores it in the database, the private key encrypted — no manual configuration is required.

The database is the only place the server reads the key pair from. On each start, the server checks it in this order:

1. If the database already holds a key pair, that pair is used, and the `VAPID_PUBLIC_KEY`/`VAPID_PRIVATE_KEY` environment variables are ignored.
2. Otherwise, if both environment variables are set, their pair is copied into the database. This lets a new installation start with keys you already have.
3. Otherwise a new pair is generated and stored. If only one of the two variables is set, it is ignored with a warning in the log.

After that, change the pair only through the API described below.

!!! note "Upgrading"
    Older versions read `VAPID_PUBLIC_KEY`/`VAPID_PRIVATE_KEY` on every push when the database held no keys. The first start after the upgrade copies them into the database, so existing browser subscriptions keep working and nothing needs to change. From then on, editing the variables has no effect: use `PUT /api/notifications/push/vapid-key` to replace the pair. You can remove the variables from your deployment. Older versions also stored the private key in plaintext. The first start after the upgrade encrypts it with a key derived from `ASSIMILATE_SECRET_KEY`. Database backups made before the upgrade still hold it in plaintext; if somebody else may have read one, [replace the pair](#custom-vapid-keys).

### Viewing the VAPID Public Key

The VAPID public key is available at:

```http
GET /api/notifications/push/vapid-key
```

This returns `{ "public_key": "<base64url>", "configured": true }`.

### Custom VAPID Keys

If you need to use your own VAPID keys (e.g. migrating from another server), you can set them via the API:

```http
PUT /api/notifications/push/vapid-key
Content-Type: application/json

{
  "public_key": "<base64url-encoded public key>",
  "private_key": "<base64url-encoded private key>"
}
```

You can generate a key pair with:

```bash
npx web-push generate-vapid-keys
```

!!! warning
    Changing VAPID keys invalidates all existing browser push subscriptions. Users will need to re-create their Web Push channels to re-subscribe.

### Docker

No special volume mounts or environment variables are needed. VAPID keys are stored in the database and persist across container restarts automatically. Set `VAPID_PUBLIC_KEY` and `VAPID_PRIVATE_KEY` only to seed a fresh database with an existing pair.

## Testing

Choose **Send test** in the **...** menu of a channel's page to send a sample notification and verify the configuration. A message at the bottom of the screen says whether the test was sent, or why it failed, including what a messaging service such as Telegram said was wrong; a service that does not answer in time fails the test with a timeout rather than leaving it waiting. Check the channel's **Delivery history** to see delivery status and error messages for recent notifications.

## Delivery History

The Notifications page's **History** tab shows the 20 most recent notification deliveries across every channel; each channel's page shows its own under **Delivery history**. Each row shows:

- The event type and the channel name
- A status dot: sent or failed
- When it was sent

With more than one channel, pick a channel above the list to show only its deliveries.

Click a row to open it and see the time, channel, status, the full error message and the raw event payload that was sent to the channel — useful when an error message is too long to read in the row, or when you need to see exactly which fields (hostname, repo, archive name, etc.) were included in the notification.

![Notification history with an expanded delivery row](assets/screenshots/notifications-history-expanded.png)

An error message names at most the host a notification was sent to. The rest of a webhook URL or push endpoint works like a password, so it is left out of the delivery history and of the server log.

Failed deliveries are logged but not retried automatically. Fix the channel configuration and use **Send test** to verify.
