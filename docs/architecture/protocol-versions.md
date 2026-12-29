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
  - An older app does not show the choice and drops it when it saves the channel again. The service then refuses a mail server on the local network and keeps the stored channel.
  - An older service ignores the choice and goes on refusing a mail server on the local network.
  - An older app does not show `problem`. It still sees the reason in the service status and in the answer to a test notification.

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
| `crates/uplink-agent/tests/ipc_transport.rs` | A previous-version client connects to a real agent and is answered on its version |
| `crates/uplink-app/src/shell/degraded.rs` tests | The banner and guidance for each refused side, and no banner for a previous-version service |
