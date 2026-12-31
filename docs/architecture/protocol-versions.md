# IPC protocol versions

Audience: developers changing wire types in `crates/uplink-proto` or the handshake.

The app and the Arcane Uplink service are released together and the installer updates both, so a matching pair is the normal case. Mixed pairs still happen: an app left running through an upgrade, or a new app against a service that has not been updated yet. This page defines what each pairing does.

## Policy

| Pairing | Result |
|---|---|
| Same protocol version (N) | Connects normally |
| One version apart (N and N-1, either side newer) | Connects on N-1. A newer service filters its replies through `compat::PeerCompat`; a newer app's features that need N get the older service's refusal (see below) |
| Two or more versions apart, or a version this build does not know | Refused with `HandshakeRejection::VersionMismatch`; the app's banner names the half to update |

- `PROTOCOL_VERSION` is 3, the 1.0 baseline. `SUPPORTED_PROTOCOL_VERSIONS` is `[PREVIOUS_PROTOCOL_VERSION, PROTOCOL_VERSION]` (`crates/uplink-proto/src/handshake.rs`), and the handshake picks the highest version both sides list.
- Version 2 is the 0.5.0 release line. Version 1 (0.1.0) is refused.
- `OutdatedSide::from_server_supported` decides which half is older from the versions the service listed; `shell/degraded.rs` turns that into the banner and the "How to fix this" text.
- `RESTART_MIN_VERSION` in `features/settings/agent.rs` gates one feature on the service's release version. It is independent of the protocol version.

## Wire rule: additive only

Every change inside a protocol version is additive, as the append-only rules in [contracts.md](contracts.md#append-only-rules) describe:

- New struct fields carry `#[serde(default)]`. Frames are MessagePack with named fields, so an older decoder ignores fields it does not know.
- New enum variants go last. An older peer cannot decode a variant it does not know, so a new variant must only reach a peer that asked for it (a reply to a new command), or be filtered for older peers in `compat.rs`, or use a type that already decodes unknown values (`EventKind::Other`).
- New commands and pillars need no shim. An older service answers a new pillar with `UnknownPillar`, which the app maps to "Update the Arcane Uplink service to use this", and a command it cannot decode with `BadRequest` ("The request was not understood. Make sure Arcane Uplink and its service are the same version, then try again.", in `crates/uplink-agent/src/dispatch.rs` since 0.5.0).

## Additive changes within version 3

- `resources` `ReadCommand::MemoryBreakdown` and `Response::MemoryBreakdown(MemoryBreakdown)`, appended last. The reply only reaches a peer that sent the command, and an older service answers the command with `BadRequest`, so no version bump or `compat.rs` filter is needed. Golden frames `memory_breakdown_request` and `memory_breakdown_reply` pin the bytes.
- `resources` `UsageMetric::Network`, `UsageMetric::Gpu` and `UsageMetric::GpuMemory`, appended last. They only appear in a `ProcessHistoryQuery` the app sends and in the reply to it, and an older service answers a query it cannot decode with `BadRequest`, so no bump is needed. `Network` is query-only: it is answered from the network flow history and is not a stored per-app usage metric.
- `events` exclusion and mode fields, all serde-defaulted and absent from the wire at their defaults, so older payloads decode unchanged and `EVENT_SETTINGS_SCHEMA` stays 3:
  - `EntityExclusion.pattern`, an optional regex matched against the event's path subject. An entry without it keeps the earlier exact-key meaning.
  - `EventSettings.excluded_mode` (`ExcludedMode`: `Log`, the default, or `Ignore`).
  - `WatchGuard.excluded_mode` and `WatchGuard.system_file_exclusions`, so the privileged `SetWatchPaths` command can change the `SystemFileChanged` exclusion list and the mode. `SetSettings` refuses those changes (see [contracts.md](contracts.md#event-criticality-protocol-version-2)).
  - New `ExclusionSubject` variants `Path`, `Release`, `Action` and `Source`, and new `ExclusionProblem` variants `PatternEmpty`, `PatternTooLong`, `PatternInvalid`, `PatternTooComplex` and `DuplicatePattern`. Both are app-side types that never cross the wire as values (the subject follows from the event kind and a refusal reaches the app as a `BadRequest` message), so an older peer is unaffected.
- `alerts` `ChannelKind::Smtp.allow_private_networks` and `ChannelView.problem`, both serde-defaulted and absent from the wire at their defaults. Golden frames `mail_channel_request` and `mail_channel_reply` pin the bytes.
  - An older app does not show the choice. The service keeps the stored choice when that app saves the channel again (see [Settings an older app does not know](#settings-an-older-app-does-not-know)).
  - An older service ignores the choice and goes on refusing a mail server on the local network.
  - An older app does not show `problem`. It still sees the reason in the service status and in the answer to a test notification.

- `Request.defaulted`, serde-defaulted and absent when empty. A `Configure` request names the settings fields it left out because they are at their default. An older service ignores the list. Golden frame `configure_request` pins the bytes.
- `actions` `JobView.deleted_items`, serde-defaulted and absent when unknown. A cancelled delete carries the number of items it had already removed. An older app ignores it, and an app that gets no number from an older service says only that the action was cancelled. Golden frame `cancelled_delete_reply` pins the bytes.
- `updates` `UpdateStatus.install_overdue`, serde-defaulted and absent when false. It marks an `Installing` state whose installer still runs past the usual time. An older app ignores it and goes on showing the install as running. Golden frame `overdue_install_push` pins the bytes.

- `agent` `ReadCommand::Proxy`, `ConfigureCommand::SetProxy(ProxyChange)`, `ConfigureCommand::TestProxy`, `Response::Proxy(ProxyView)` and `Response::ProxyTest(ProxyTest)`, appended last. The replies only reach a peer that sent the command, and an older service answers the commands with `BadRequest`. Golden frames `set_proxy_request`, `proxy_reply`, `test_proxy_request` and `proxy_test_reply` pin the bytes.
  - The user name and password only travel towards the service, in `ProxyLoginChange::Set`. `ProxyView` says whether they are stored.
  - `ProxyLoginChange::Keep`, also the meaning of an absent `login`, keeps them only while the address stays the same.
- `resources` `ResourceCapabilities.smart_problem` and `ResourceCapabilities.smart_details`, serde-defaulted and absent when empty. They say why disk health cannot be read and which disk decided each volume's `DiskStats.smart`. An older app ignores them and still gets `Passed`, `Failing` or `Unknown`. `SmartProblem` and `SmartUnknownReason` decode a value they do not know as `HelperFailed` and `Unsupported`, so a new reason needs no filter. Golden frame `disk_health_push` pins the bytes.
- `agent` `ReadCommand::DiskHealthSetup`, `ConfigureCommand::SetUpDiskHealth` and `Response::DiskHealthSetup(DiskHealthSetupView)`, appended last. The reply only reaches a peer that sent one of the commands. An older service answers them with `BadRequest`, a service on Windows with `Unimplemented`. `DiskHealthSetupBlock` and `DiskHealthSetupOutcome` decode a value they do not know as `NotInstalled` and `Failed`. Golden frames `set_up_disk_health_request` and `disk_health_setup_reply` pin the bytes.
- `agent` `ProxyTest.unsent`, serde-defaulted and absent when false. It marks a test that failed before anything was sent, so the app does not say which route failed. An older app ignores it and shows the text it always did, and an older service never sends it.

## Settings an older app does not know

A settings command replaces the whole stored value, and an older app drops the fields it does not know when it reads the settings. Before the service runs such a command, `crates/uplink-proto/src/compat/unsent.rs` finds the fields the request does not contain, and the dispatcher (`crates/uplink-agent/src/dispatch.rs`) reads the stored value and fills them in. If the stored value cannot be read, the save is refused.

Covered types:

| Pillar | Command | Settings type |
|---|---|---|
| `agent` | `SetLocalApi` | `LocalApiConfig` |
| `agent` | `SetStorage` | `StorageSettings` |
| `agent` | `SetProxy` | `ProxyChange` with `ProxyConfig`; the login is never filled in |
| `alerts` | `UpsertRule` | `Rule` |
| `alerts` | `UpsertChannel` | `ChannelConfig` with `ChannelKind` |
| `alerts` | `SetQuietHours` | `QuietHours` |
| `events` | `SetSettings` | `EventSettings` |
| `events` | `SetWatchPaths` | `WatchGuard` |
| `installs`, `network`, `resources`, `updates` | `SetSettings` | `InstallsSettings`, `NetworkSettings`, `ResourceSettings`, `UpdateSettings` |
| `reachability` | `UpsertTarget` | `Target` |

Rules:

- A field named in `Request.defaulted` was left out because it is at its default, so the default is used. Any other absent field is one the app does not know, so the stored value is kept.
- Releases that do not send `Request.defaulted` are judged by `RELEASED_DEFAULTED`, which lists the fields that a release may leave out at their default and the protocol version that introduced each. Do not add new fields to it.
- Map keys and list entries are never put back, so what the app removed stays removed. A list entry gets its unknown fields back only when every field the app sent matches the stored entry.
- The fields of an enum variant are filled in only when the stored value has the same variant.
- `schema_version` is never filled in, because its absence marks an old layout.
- A new command that replaces settings needs an entry in the `SettingsCommand` implementation of its pillar.

Limits:

- Apps 1.0 to 1.2 use version 3 but do not know `EventSettings.excluded_mode` and `EntityExclusion.pattern`. The service cannot tell them from later version 3 apps, so a save from one of them still resets both.
- A list entry that the older app edited loses the fields that app does not know.

## Bumping the version

Bump `PROTOCOL_VERSION` only when a change cannot be made additive, or when the service would send a value the previous version cannot decode in a reply it did not ask for (3 was bumped for the new `ResourceMetric` variants in the `ListSeries` reply).

1. Set `PREVIOUS_PROTOCOL_VERSION` to the old `PROTOCOL_VERSION` and raise `PROTOCOL_VERSION` by one. Anything older drops out of `SUPPORTED_PROTOCOL_VERSIONS`.
2. In `crates/uplink-proto/src/compat.rs`, filter or rewrite what the previous version cannot decode, keyed on the version that introduced it, and remove filters for versions no longer supported. `PeerCompat::adapt_reply` runs on every reply the service sends (`crates/uplink-agent/src/session.rs`).
3. Capture the previous version's golden frames from the last release with that version: build its `uplink-proto` in a worktree and encode the frames `crates/uplink-proto/tests/golden_frames.rs` lists, into `tests/fixtures/frames/v<previous>/`. Delete the frames of versions no longer supported.
4. Regenerate the current frames with `UPDATE_GOLDEN_FRAMES=1 cargo test -p uplink-proto --test golden_frames` and review the diff of `tests/fixtures/frames/v<current>/`.
5. Update the version numbers in the handshake unit tests and `tests/protocol_versions.rs`.

## Tests

| Test | Covers |
|---|---|
| `crates/uplink-proto/tests/protocol_versions.rs` | Which version pairs negotiate and which are refused, and which side the refusal names |
| `crates/uplink-proto/tests/golden_frames.rs` | Previous-version frames from the release decode with current types; current frames match the reviewed golden files; the shim sends the previous version exactly what that release sent |
| `crates/uplink-proto/src/compat/unsent/tests.rs` | Every settings type keeps each field that a request does not contain; removed entries stay removed |
| `crates/uplink-agent/tests/older_app_settings.rs` | The service completes and stores a save from an older app, and refuses it when the stored settings cannot be read |
| `crates/uplink-agent/tests/ipc_transport.rs` | A previous-version client connects to a real agent and is answered on its version |
| `crates/uplink-app/src/shell/degraded.rs` tests | The banner and guidance for each refused side, and no banner for a previous-version service |
