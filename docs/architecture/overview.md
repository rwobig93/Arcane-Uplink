# Architecture overview

Audience: developers who are new to the codebase and want to know which process does what, how data moves and where to add a feature. Frozen type and ownership rules are in [contracts.md](contracts.md); the app and service version policy is in [protocol-versions.md](protocol-versions.md).

## Processes

Arcane Uplink is two cooperating programs that talk over a local IPC channel:

| Process | Binary | Runs as | Job |
|---|---|---|---|
| Agent | `uplink-agent` | A Windows service (LocalSystem) or a systemd unit (account `arcane-uplink`); `console` mode in development | Runs the collectors, owns the SQLite store, evaluates alert rules, serves IPC |
| App | `uplink-ui` (package `uplink-app`) | The signed-in user | The iced desktop UI, tray icon and widgets; connects to the agent |
| Helpers | `uplink-agent` subcommands | Elevated or root, short lived | `elevated-action` and `elevated-scan` (Windows, one UAC prompt each), `act-helper` and `smart-helper` (Linux root, socket activated), `update-helper` and `disk-setup-helper` (Linux root, started by polkit rule) |

The agent is the only component that holds privilege and the only owner of stored data. The app never trusts itself for authorisation: the agent re-derives the caller's tier on every request. When no agent is reachable the app starts in a degraded mode that runs unprivileged collectors in-process and serves reads only.

## Crates

One line per area, `path - what lives here / when to look here`:

- `crates/uplink-proto/` - IPC envelope, MessagePack framing, handshake, per-pillar command and event types, transport (named pipe, Unix socket). Look here when changing anything that crosses the wire
- `crates/uplink-core/` - domain types shared by every crate: permission tiers, collector trait, entity safety policy, URL guard and proxy decision (`net_guard/`), service-check condition language, CSV/JSON export and HTML/PDF incident reports
- `crates/uplink-collectors/` - one directory per pillar (`resources`, `installs`, `network`, `reachability`, `host_changes`) with `common/` (OS-agnostic), `windows/` and `linux/`; `service.rs` is the seam the agent builds pillars through
- `crates/uplink-store/` - SQLite store: migrations in `migrations/`, one batched writer, rollup and retention jobs, downsampled queries, per-domain repositories in `src/repos/`
- `crates/uplink-enrich/` - GeoIP, ASN and reverse-DNS enrichment for remote endpoints
- `crates/uplink-osops/` - OS operations shared by the app, the agent and the Linux helper: process termination, reparse-safe delete, lock holders, volumes, disk scanning including the NTFS MFT reader
- `crates/uplink-agent/` - the agent binary: `runtime/` (wiring of store, pillars, settings, maintenance), `dispatch.rs` and `authz.rs` (tier checks), `alerts/`, `updates/`, `actions/`, `elevated/`, `act_helper/` and `smart_helper/` (the helpers), `local_api/` (optional read-only REST API), `service_windows.rs` and `systemd.rs` (service hosts)
- `crates/uplink-host/` - GUI-framework-independent host logic used by the app: IPC client and router, tray settings, widgets, shell actions, paths
- `crates/uplink-app/` - the iced UI: `shell/` (window, navigation, popups), `features/` (one directory per page), `kit/` (shared components), `theme/`, `entity/` (entity actions facade), `platform/` (OS integration)
- `crates/uplink-ebpf/` - Linux eBPF programs for per-app network attribution; built separately and excluded from the workspace
- `xtask/` - `cargo xtask <command>`: build, test, lint, verify, version, changelog, signing
- `packaging/` - Windows (NSIS), Linux (deb, rpm, AppImage) and updater (manifest, signing) packaging
- `scripts/` - wrappers around `xtask`, CI logic in `scripts/ci/`, performance harness in `scripts/perf/`, doc tooling in `scripts/docs/`

## Data flow

```text
collectors -> pillar backend -> persistence adapter -> store (SQLite)
                   |                                        |
                   +--> alert fan-in -> alert engine        |
                   v                                        v
             IPC session  <------------- queries ----------+
                   |
        named pipe / Unix socket
                   |
             uplink-host client -> router -> feature State/Message -> view
```

1. Collectors sample the machine on their own schedule and hand results to their pillar backend. Pillars emit raw signals to the alert fan-in; rule logic stays in `crates/uplink-agent/src/alerts/`
2. Persistence adapters in `crates/uplink-agent/src/runtime/persistence/` write through the store's single writer. Rollup and retention jobs keep history within the configured bounds
3. An IPC session (`crates/uplink-agent/src/session.rs`) decodes each frame, passes it through `dispatch.rs` for tier authorisation and calls the pillar service. Live updates travel as subscriptions
4. `uplink-host` owns the client connection and routes replies and events to the app, which keeps one `State`, `Message`, `update` and `view` per feature

## Crash recovery

Release builds use `panic = "abort"`, so a panicking collector ends the agent process instead of being restarted in place. The service manager restarts it: systemd through `Restart=on-failure` with `RestartSec=2` in `arcane-uplink-agent.service`, and the Windows SCM through the `sc.exe failure` recovery actions (restart after 5 s, then 60 s) with `failureflag 1` set in `packaging/windows/scripts/postinstall.ps1`. Collectors that merely return or fail to start are restarted with backoff inside the agent

## Privilege model

Every request carries a permission tier (`uplink_core::tier::PermissionTier`), and the agent checks it before decoding the body:

| Tier | Allows | Windows | Linux |
|---|---|---|---|
| `Read` | Reading collector data, events and alert state | Any interactive local user | Members of the socket group |
| `Configure` | Changing settings, channels, rules, retention; requesting a signed update install | Any interactive user, then a consent class (below) | polkit `dev.arcaneuplink.configure` or `configure-egress` |
| `Act` | Ending processes, controlling services, deleting, inspecting what the caller cannot read; `actions` pillar only | SYSTEM or an elevated administrator token; an unelevated app gets one action through the per-action UAC helper | polkit `dev.arcaneuplink.act` or `dev.arcaneuplink.inspect`, performed by the root helper |

On Windows every `Configure` command also has a consent class in `ConsentPolicy::TABLE` (`crates/uplink-agent/src/authz.rs`): `LocalSetting` (any interactive user), `Egress` (changes where the agent connects, any interactive user, bounded by the URL guard) and `Privileged` (needs an elevated administrator or SYSTEM). A command without a row is `Privileged` (fail closed). The full reasoning, the numbered trust boundaries (B1 to B20) and the accepted residual risks are in [the privilege boundary review](../security/privilege-boundary-review.md).

## Where to add things

| You want to add | Do this | Also update |
|---|---|---|
| A command or event to an existing pillar | Append to the pillar's types in `crates/uplink-proto/src/<pillar>.rs` (new fields `#[serde(default)]`, new variants last); handle it in the pillar service | The command's tier and, on Windows, its `ConsentPolicy::TABLE` row; golden frames if a new protocol version is needed ([protocol-versions.md](protocol-versions.md)) |
| A new pillar | New `proto/<pillar>.rs` with one `pub mod` line, `collectors/<pillar>/{common,windows,linux}`, a `service.rs` `build` function, registration in `runtime/pillars.rs` | The per-pillar table in [contracts.md](contracts.md) |
| A store table or column | A new numbered file in `crates/uplink-store/migrations/` and a repository method in `src/repos/`; never edit an applied migration | The schema constant and migration tests in `crates/uplink-store/src/schema.rs` |
| An app page | A directory under `crates/uplink-app/src/features/<name>/` plus the route in `features/mod.rs` | Screens guide in `docs/user/screens.md` |
| A shared UI component | A new file in `crates/uplink-app/src/kit/` plus its `mod` line | UI wording rules in [ui-text-style.md](../development/ui-text-style.md) |
| A privileged action | A command in the `actions` pillar behind `Authorizer::authorize_act`, safety policy in `uplink_core::entity_policy`, an audit row | A section in the privilege boundary review |

## Version compatibility

The app and the service ship together, and the installer updates both. Mixed pairs still happen, so the handshake negotiates a protocol version: the current version and the one before it connect, anything further apart is refused with a banner that names the half to update. Changes inside a version are additive. [protocol-versions.md](protocol-versions.md) has the policy, the compatibility shim and the steps for a version bump.
