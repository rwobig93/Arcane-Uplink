# Pillar contracts and file ownership

Audience: contributors adding or changing a pillar, wire type or shared module, including several people working in parallel. The contracts below are frozen. Implement against them without editing shared files, except where an append-only rule says so. For the bigger picture see [overview.md](overview.md).

## Layers

- `crates/uplink-proto/src/<pillar>.rs` - wire types. `Command { Read(..), Configure(..) }` implementing `PillarCommand`, plus `Topic`/`Event` implementing `PillarTopic`. Only the `actions` pillar has an `Act` namespace (see "Entity actions").
- `crates/uplink-proto/src/query.rs` - shared `UnixMs`, `TimeRange`, `HistoryQuery` (range + max points), `EventQuery` (range + limit), `SeriesPoint`.
- `crates/uplink-collectors/src/<pillar>/common/` - OS-agnostic traits, shared logic and re-exports of the proto wire types.
- `crates/uplink-collectors/src/<pillar>/{windows,linux}/` - OS implementations.
- `crates/uplink-collectors/src/<pillar>/service.rs` - `pub fn build(ctx: &PillarBuildContext, store: Arc<dyn <Persistence>>) -> Result<PillarParts<Command, Topic>, BuildError>`.
- `crates/uplink-collectors/src/service.rs` - the seam: `PillarBackend` (mirrors `uplink_agent::dispatch::PillarService`), `PillarParts { backend, collectors }`, `PillarBuildContext { privilege_mode, alerts: AlertSink, settings: Arc<dyn SettingsStore>, enricher: Arc<dyn Enricher> }`, `UnimplementedBackend`.
- `crates/uplink-collectors/src/error.rs` - `SourceError`, `PersistError`, both convertible to `RemoteError`.

`uplink-collectors` must not depend on `uplink-store` or `uplink-enrich`. Bundled SQLite breaks `cargo check --target x86_64-unknown-linux-gnu` from Windows. Persistence and enrichment are traits implemented later in the agent.

## Per-pillar contracts

| Pillar | Proto | Common traits/structs | Persistence trait |
|---|---|---|---|
| resources | `resources.rs` (`ResourceSnapshot`, `SeriesKey`, `ResourceCapabilities`) | `ResourceSampler`, `CounterRates`, `metric_samples`, `MetricSample` | `MetricSink` |
| installs | `installs.rs` (`PackageRecord`, `PackageKey`, `InstallEvent`, `InstallsCapabilities`) | `PackageSource`, `ChangeStrategy`, `JournalBatch`, `InventoryDiff` | `InstallsPersistence` |
| network | `network.rs` (`FlowStat`, `LiveView`, `ActivityEvent`, `NetworkCapabilities.byte_counts_available`) | `FlowKey`, `FlowCounters`, `FlowAggregator`, `FirstSeenTracker`, `DnsCache`, `FlowSource`, `DnsObserver` | `FlowPersistence` |
| reachability | `reachability.rs` (`Target`, `ProbeRun`, `HopStat`, `ReachabilityEvent`, `ReachabilityCapabilities.probe_modes_available`) | `Prober`, `resolve_target`, `stats::{summarise, hop_stat}`, `PathAnalyzer` (signature only) | `ProbePersistence` |
| alerts | `alerts.rs` (`AlertInput`, `Rule`, `ChannelConfig`, `Secret`, `AlertRecord`, `ToastNotification`) | engine lives in `crates/uplink-agent/src/alerts/` | `uplink-store` alerts repo |
| updates | `updates.rs` (`UpdateStatus`, `ReleaseInfo`, `ReleaseAsset`, `InstallState`, `InstallFailure`, `InstallOutcome`, `UpdateSettings`), `schedule.rs` (`QuietHours`, shared with alerts) | agent-only, no collectors: `crates/uplink-agent/src/updates/` (`UpdatesHub`, `ReleaseChecker`, `UpdateVerifier`, `PackageDownloader`, `PlatformInstaller`) | `SettingsStore` keys `updates.settings`, `updates.auto_update_attempt`, `updates.install_launch` |

`AlertInput` is the single alert engine input. Pillars emit it through `ctx.alerts.emit(..)`, which never blocks and counts drops. Emit raw signals only. Rule logic belongs to the alerts engine.

## File ownership

| Area | Owns (exclusive) |
|---|---|
| alerts and notifiers | `crates/uplink-agent/src/alerts/**`, notifier code, `actions_log` store addition. `crates/uplink-proto/src/alerts.rs` is append-only |
| UI shell | `crates/uplink-app/src/shell/**`, `crates/uplink-app/src/features/mod.rs` (routes append-only), `crates/uplink-host` tray/settings (see "iced app file ownership") |
| resources | `crates/uplink-collectors/src/resources/{windows,linux}/**`, `resources/service.rs`, `tests/fixtures/resources/**` |
| installs Windows | `crates/uplink-collectors/src/installs/windows/**`, `tests/fixtures/installs/windows/**` |
| installs Linux | `crates/uplink-collectors/src/installs/linux/**`, `tests/fixtures/installs/linux/**`, `scripts/test-installs-linux-containers.sh` |
| network Windows | `crates/uplink-collectors/src/network/windows/**`, `tests/fixtures/network/windows/**`, `scripts/test-network-windows.ps1` |
| network Linux | `crates/uplink-collectors/src/network/linux/**`, `crates/uplink-ebpf/**`, `tests/fixtures/network/linux/**`, `scripts/test-network-linux.sh` |
| reachability | `crates/uplink-collectors/src/reachability/common/analysis.rs` (new), `reachability/{windows,linux}/**`, `reachability/service.rs`, `tests/fixtures/reachability/**`, additive `probe_runs`/`hops` migration |
| Integration step (later) | `crates/uplink-agent/src/run.rs`, `host.rs` wiring, the `PillarBackend -> PillarService` adapter, store/enrich/settings trait impls |

Frozen after this step (no other area edits them): `<pillar>/common/**` (except reachability adding `analysis.rs`), `crates/uplink-collectors/src/{service.rs,error.rs,lib.rs}`, `<pillar>/mod.rs`, `installs/service.rs`, `network/service.rs`, `crates/uplink-proto/src/query.rs`.

### Sign-off: `reachability/common/scheduler.rs`

Reachability added `reachability/common/scheduler.rs` to the frozen `common` directory, but only `analysis.rs` was allowed. The addition was signed off and the file is now frozen like the rest of `common`:

- Public surface: `Jitter`, `SchedulerConfig`, `DueRun`, `ProbeScheduler` (`upsert`, `remove`, `request_now`, `take_due`, `complete`, `next_wakeup`), `EchoOutcome` and `TtlSweep`.
- Consumers: `reachability/service.rs` and the Windows and Linux ICMP and trippy probe modules.
- The scheduler is OS-agnostic, so it belongs in `common`. Change it only through a contracts update.

### Addition: `resources/common/virt.rs`

`resources/common/virt.rs` was added to the frozen resources `common` directory, following the `net_link.rs` precedent, and is frozen like the rest of it:

- Public surface: `VirtualMachine` (`detect(manufacturer, product)`, `vendor()`, `no_sensor_reason()`) and `VIRTUAL_MACHINE_REASON_PREFIX`.
- Consumers: `resources/windows/thermal_zone.rs` (SMBIOS system identity) and `resources/linux/sampler.rs` (`/sys/class/dmi/id`). Both put the reason in `ResourceCapabilities::cpu_temps_requires`, and the Temperatures tab recognises it by the prefix.
- Matching is pure and OS-agnostic. Change it only through a contracts update.

### Addition: `resources/common/process_usage.rs`

`resources/common/process_usage.rs` was added to the frozen resources `common` directory, following the `net_link.rs` precedent, and is frozen like the rest of it:

- Public surface: `AppKey` / `AppKind`, `ProcessUsageRow` / `ProcessUsageTick`, `ProcessUsageAggregator` (`observe`), `UsageTickRows` / `UsageRow` / `UsageApp` / `UsageMetric`, and the constants `PROCESS_USAGE_TICK`, `TOP_APPS`, `MAX_TRACKED_PROCESSES`, `MAX_APPS`, `OTHER_APP_ID`, `TOTAL_APP_ID`.
- Trait amendment: `ResourceSampler::process_usage(&mut self) -> Result<Option<ProcessUsageTick>, SourceError>` is a defaulted method returning `Ok(None)`. The Windows and Linux samplers override it with cumulative per-process counters; `ResourceCapabilities::process_io` (`ProcessIoScope`) says what the I/O counters cover.
- Consumers: the resources service tick that feeds the per-app usage store, and the OS samplers. `AppKey::id` comes from `AppIdentity::derive_id`, so app ids match the network pillar.
- The aggregator is pure and OS-agnostic. Change it only through a contracts update.

### Amendment: per-app usage recording and query

- `MetricSink` (frozen `resources/common/persist.rs`) gains two defaulted methods that return an unsupported `PersistError`: `record_process_usage(UsageTickRows)` and `process_history(ProcessHistoryQuery) -> ProcessHistory`. The agent's `StoreMetricSink` implements them over `ProcessUsageRepo` (`with_process_usage`); the pillar factory signature is unchanged. The runtime fills `ProcessHistory::io_scope` and `recording`.
- Wire, appended to `uplink-proto/src/resources.rs`: `ReadCommand::ProcessHistory(ProcessHistoryQuery)`, `Response::ProcessHistory(ProcessHistory)`, `UsageMetric`, `ProcessHistoryApp` (`kind` is a tag string so a future kind still decodes) and `ResourceSettings::process_history_enabled` (default `true`; settings stored before it decode as on). No `PROTOCOL_VERSION` bump.
- `ProcessHistory` is `Read` tier. Limits are refused with `BadRequest`, never clamped: `max_buckets` 1-1000, `top` 1-20, and a non-empty range no longer than the largest hourly retention (1825 days).
- The resources service records a tick every `PROCESS_USAGE_TICK` independent of subscribers while `process_history_enabled` is on. A sampler returning `None` ends the cadence without affecting health; a failed read or write degrades collector health ("per-app usage not persisted: ...") until a later tick succeeds.

### Amendment: CPU sensor status

- Wire, all appended with `#[serde(default)]`: `ResourceCapabilities::cpu_sensor: Option<CpuSensorStatus>`, `ReadCommand::ProbeCpuSensor`, `Response::CpuSensor(CpuSensorStatus)`. `CpuSensorStatus` carries `state` (`CpuSensorState`: `Reading`, `Waiting`, `Off`), `cause` and `remedy` as tag strings, a one-sentence `detail`, `CpuSensorFacts`, `checked_unix_ms` and `next_check_unix_ms`. No `PROTOCOL_VERSION` bump.
- `cause` holds `CpuTempCause::tag()` and `remedy` holds `CpuSensorRemedy::tag()` as text, the same choice as `cpu_temps_requires`: an unknown enum variant fails the whole message, an unknown tag only drops to showing `detail`. `CpuTempCause` gains `DeviceMissing`, `DeviceDisabled`, `DeviceProblem`, `DriverBlocked`, `RestartPending`, `AccessDenied`, `DriverOutdated`; `DeviceError` gains `code` (tag `device_error=<step>:<code>`, the legacy `device_error=<step>` still parses). `cpu_temps_requires` keeps carrying `cause.reason()`.
- `ProbeCpuSensor` is `Read` tier: it re-reads OS state and reopens a device handle the agent already uses, and changes no configuration or system state.
- Trait amendment: `ResourceSampler::probe_cpu_sensor(&mut self) -> Option<CpuSensorStatus>` is a defaulted method returning `None`; the Windows sampler overrides it. The service runs it on `spawn_blocking`, coalesces probes within 2 s of the previous forced probe into that probe's status, clears the cached snapshot after a real probe, and answers `Unimplemented` ("The CPU package sensor check exists on Windows only") when the sampler returns `None`.

### Amendment: pressure contract

- Wire, appended: `PressureStats::detail: Option<PressureDetail>` (`source: PressureSource`, per-resource `PressureResource { some, full: Option<PressureWindows { avg10, avg60, avg300 }>, some_total_us, full_total_us }`, `windows: Option<WindowsPressureFacts>`), `ResourceCapabilities::pressure_requires`, `ResourceMetric::PressureMemoryFullAvg10` and `PressureIoFullAvg10`. `PressureStats` is no longer `Copy`. The three `*_some_avg10` fields keep their meaning on every OS and stay the stored series.
- `metric_samples` (frozen file) additionally emits `pressure.memory_full_avg10` and `pressure.io_full_avg10` when `detail` carries a memory or I/O `full` reading.
- Linux reads system PSI, else the agent's own cgroup v2 PSI, else reports `pressure_requires`. System-wide CPU `full` is dropped (undefined, reported as zero by the kernel since 5.13).
- `resources/linux/cgroup.rs` was removed; per-unit pressure is not read.

### Amendment: memory breakdown

- Wire, appended: `ReadCommand::MemoryBreakdown` and `Response::MemoryBreakdown(MemoryBreakdown)`. `MemoryBreakdown` is `#[serde(default)]`: `total` in bytes, every other figure `Option<u64>` bytes (`None` where the OS or the service's privileges do not expose it). No `PROTOCOL_VERSION` bump; an older service answers `BadRequest`. Wire bytes pinned in `crates/uplink-proto/tests/golden_frames.rs`.
- `uplink-proto/src/resources/memory_allocation.rs` (`allocate`, `MemoryAllocation`, `MemoryCategory`, `ProcessMemory`) is the only definition of how a breakdown and per-category process sums become the seven Memory tab categories; they always sum to `total`. Both OSes and the app use it unchanged; change it only through a contracts update.
- `MemoryBreakdownSource` (in `resources/service.rs`, not the frozen `common`) is the per-OS reader. The service reads it on `spawn_blocking` only when asked and reuses a breakdown younger than 1 s. Windows: `resources/windows/memory.rs`. Elsewhere a totals-only reader (total and free) answers until an OS reader replaces it.

## Shared pillars with two OS implementations (installs, network)

- `installs/service.rs` and `network/service.rs` are cfg-dispatch files written by the contracts step. They call `platform::build(ctx, store)`, where `platform` is `windows` or `linux`.
- Each OS implementation provides `pub fn build(ctx: &PillarBuildContext, store: Arc<dyn InstallsPersistence | FlowPersistence>) -> Result<PillarParts<Command, Topic>, BuildError>` in its own `<os>/mod.rs`, replacing the placeholder body. Do not change the signature.
- Each OS implementation provides the full `PillarBackend` for its OS inside its own directory. Reuse `common` logic, do not fork it. If OS-agnostic logic is missing from `common`, write it privately in your OS directory and report it for later hoisting. Do not edit `common`.

## Append-only rules

- Which app and service versions connect, and when an append needs a protocol version bump or a `compat.rs` filter: [protocol-versions.md](protocol-versions.md).
- `crates/uplink-proto/src/lib.rs` - add one `pub mod <name>;` line only. `cargo fmt` sorts these lines, so do not hand-order them.
- `crates/uplink-proto/src/{installs,network}.rs` (the Installs page is shown as "Software"; its `installs` route alias, pillar id and proto module stay) - shared by two OS implementations. Prefer `PackageRecord::extra` (installs) and optional fields that already exist. When a new field is unavoidable, append it at the end of its struct with `#[serde(default)]`, or append a new enum variant at the end. Never reorder, rename or remove anything.
- `ReliabilityEvent::details` (`BTreeMap<String, String>`, `#[serde(default)]`) and the `ReliabilityKind` variants `SystemCrash`, `UnexpectedShutdown`, `ServiceFailure`, `UpdateFailure`, `OutOfMemory`, `HardwareError`, `DiskError` are appended in `installs.rs`. Troubleshooting facts go in `details`; no store migration is needed because they live in `reliability_events.details_json`.
- Other proto pillar files - the owning area may append in the same way. Existing names are a contract for the UI.
- `crates/uplink-proto/src/resources.rs` hardware facts - `CpuStats::physical_cores` and `MemoryStats::speed_mts` are appended `#[serde(default)] Option<u32>` fields (`None` = unknown, never `Some(0)`), so payloads from an older agent decode.
- `crates/uplink-proto/src/resources.rs` `TemperatureReading::kind` is an appended `#[serde(default)] TemperatureKind` (`Cpu`, `Board`, `Gpu`, `Storage`, `Battery`, `Other`; `Other` is the default). Every variant exists from the start because an older app cannot decode a variant it does not know. Readings from an older agent decode as `Other`.
- `crates/uplink-collectors/src/reachability/common/mod.rs` - reachability appends `pub mod analysis;` and a re-export line only.
- `crates/uplink-app/src/features/mod.rs` - the `Route` and `FeatureMessage` enums; one entry per feature.
- Crate `Cargo.toml` files - OS implementations add dependencies only under `[target.'cfg(windows)'.dependencies]` or `[target.'cfg(target_os = "linux")'.dependencies]` in `crates/uplink-collectors/Cargo.toml`, appending lines only. Never edit the root `Cargo.toml`.

## Conventions every implementer must follow

- Time on the wire is `UnixMs` (i64 epoch ms). Use `uplink_core::time::Timestamp` internally only.
- Degraded mode is data, not an error. Report it through capability flags (`byte_counts_available`, `probe_modes_available`, `SourceAvailability::Degraded`, `ResourceCapabilities`) and `CollectorHealth::Degraded`, or `CollectorHealth::Unsupported` when the shortfall is permanent by design (see "Unsupported collector health"). Degraded byte counts are `None`, never `0`.
- Process identity is `ProcessKey { pid, start_time_ticks }`. Apps are keyed by `AppIdentity::id`.
- Settings persist via `ctx.settings.load_or_default(&settings_key(PILLAR, "settings"))` and `save_typed`. Reachability targets use `settings_key("reachability", "targets")`.
- Enrichment is batched per flush or trace via `ctx.enricher.enrich(&ips)`, never on an event hot path.
- Tests for common logic run on both OSes. OS code is cfg-gated by its parent `mod.rs`, so check the other target with `cargo check --target x86_64-unknown-linux-gnu -p uplink-collectors`.

## Sign-off: `updates` pillar

The updates work added `crates/uplink-proto/src/updates.rs` and `schedule.rs`. Its shape is now frozen:

- `Command { Read(ReadCommand), Configure(ConfigureCommand) }` like every other pillar, with no `Act` namespace. `ReadCommand { Status, Settings }`, `ConfigureCommand { CheckNow, SetSettings(UpdateSettings), Install { version } }`, `Topic::Status` -> `Event::Status(UpdateStatus)`.
- `Install` is `Configure`-tier by decision (see `docs/security/privilege-boundary-review.md`, "In-app updates"). Its only input is a version. Never add a URL, path or package field to it.
- `updates.rs` and `schedule.rs` are now append-only like the other proto pillar files.
## iced app file ownership

The desktop UI is `crates/uplink-app` (iced) over `crates/uplink-host` (framework-agnostic host logic emitting `HostEvent` through the `HostEvents` trait).

- One directory per feature under `crates/uplink-app/src/features/<name>/`. A feature owns its directory and nothing else; the exposed contract is `State`, `Message`, `State::new(&AppCtx)`, `update(&mut self, Message, &mut AppCtx) -> Task<Message>`, `view(&self, &ViewCtx) -> Element<Message>` and `subscription(&self, &AppCtx) -> Subscription<Message>`.
- `features/mod.rs` (`Route`, `FeatureMessage`, module declarations) is append-only; the feature set is fixed, so adding a feature is a deliberate, reviewed change.
- Each `kit/*.rs`, `platform/*`, `effects/scenes/*` stub belongs to the feature that fills it; `kit/mod.rs` and `platform/mod.rs` already declare every module and are not edited.
- `shell/app.rs` is owned by the shell; lifecycle and chrome behaviour plug in through `shell/startup.rs` and `shell/chrome.rs`.
- `Cargo.toml` of both crates: dependency tables are created up front; later additions append one line at the end of the relevant table. Never edit the root `[workspace.dependencies]`.
- `uplink-host` modules (`ipc`, `hostlog`, `tray_settings`, `update_exit`, `startup`, `widgets`, `geolocation`, `paths`) are owned by the host extraction; `events.rs` is shared and append-only (new `HostEvent` variants go last).

## Sign-off: `host_changes` pillar

`crates/uplink-collectors/src/host_changes/` is a collectors module added after the original freeze. It owns `mod.rs`, `common/{mod,baseline,debounce,diff,source}.rs` and `service.rs`; these are frozen like the other `common` and `service` files. Wire types are `crates/uplink-proto/src/host_changes.rs` (append-only).

- Sources implement, and never edit the files above: `InventorySource` (poll `scan() -> Vec<DeviceInfo>` for the `classes()` it covers, optional `attach(ScanWake)` for device-arrival wake-ups) in `windows/mod.rs` (`sources()`) and `linux/mod.rs` (`sources()`); `FileChangeSource` (`run(settings, ChangeEmitter, Shutdown)`) in `watch/mod.rs` (`source()`). `common/watch_list.rs` is the watcher's helper file.
- The collector diffs each scan against a persisted baseline (`BaselineStore`, implemented in the agent over `device_baseline`). A class seen for the first time seeds silently. Plug-in classes (`Usb`, `Other`) yield `DeviceAdded`/`DeviceRemoved`; hardware classes yield `HostChange::HardwareChanged`. Device changes are held for 5 s so flapping devices cancel out; file changes are emitted at once.
- Changes reach the agent as `AlertInput::HostChange`; no alert rule kind matches them. The agent's event adapter maps them to `DeviceAdded`, `DeviceRemoved`, `HardwareChanged(class)` and `SystemFileChanged`.
- `uplink-collectors` still has no `uplink-store` dependency; the agent registers the pillar in `runtime/pillars.rs` (`PillarRegistrar::with_host_changes`) with the events hub's system-file watch receiver.
- The pillar's only command is `Read::Inventory`.

## Event detail fields

- `EventRecord` carries `fields: Vec<EventField { key, value }>` and `path: Option<String>`, both `#[serde(default)]` and omitted from the wire when empty, so older payloads decode with no fields and no path. Stored in `events.fields` (JSON array of `{key, value}`) and `events.path` (migration 0009); null columns read as empty.
- Field keys are stable API: the constants in `uplink_proto::events::field` are snake_case, never renamed or reused, and the UI maps them to labels. Unknown keys must be tolerated by readers.
- Limits live in `uplink_proto::events::limits` and are enforced by the `EventDraft` builders in the agent, not by the UI: at most 32 fields per event, keys up to 48 bytes, values cut at 2 KiB on a character boundary with a trailing `...`, empty values skipped, paths up to 4 KiB.
- `path` is the absolute local path of the file or directory the event concerns. It is never a URL or a UNC path.
- Unreadable `fields` JSON in a stored row reads as no fields and logs one warning per list call.

## Event criticality (protocol version 2)

This changed the frozen `uplink_proto::events::Criticality` contract, so `PROTOCOL_VERSION` is 2 and version 1 is no longer offered: app and agent ship together, and a version 1 peer is refused at the handshake.

- `Criticality` is ordered `Log < Event < Notify < Alert` (`Criticality::ALL`). `Log`: stored and listed, never unread. `Event`: unread, no toast. `Notify`: unread and toasted by the app from `Topic::Stream`. `Alert`: unread plus a built-in alert `builtin:events:<kind id>` (which brings its own notification), so the app does not toast it again. Under version 1, `Event` meant what `Notify` means now.
- The wire and `EventSettings` encode the variant name. The store keeps the discriminant: `events.criticality` 0 = Log, 1 = Event, 2 = Notify, 3 = Alert (`EventCriticality`). Rows at 1 or above track read state. Migration 0011 rebuilt `events` with the new CHECK, mapped old rows 1 -> 2 and 2 -> 3, kept every column and index from 0008/0009, and carried the AUTOINCREMENT high-water mark over so ids are never reused.
- `KindSetting::default_for`: `DeviceAdded`, `DeviceRemoved`, `AgentServiceChanged` and every `HardwareChanged` class are `Log`; every other kind, including unknown ones, is `Notify`. The defaults apply to fresh settings only: decoding a schema 2 payload keeps stored values, and the schema 2 to 3 step only adds the service kind below. The `alert_fired` kind no longer exists; a stored `alert_fired` entry is dropped when settings decode (`SourceRef::Alert` stays for stored rows).
- `EventSettings.schema_version` (`EVENT_SETTINGS_SCHEMA` = 3) records the scale and kind set `kinds` is written in. Decoding a payload with no marker (schema 1) upgrades it: a kind at its old default takes the new default, any other `Event` becomes `Notify`, `Log` and `Alert` stay. A missing `kinds` map decodes as the current defaults. The upgraded value is written back on the next `SetSettings`. Schema 3 added `EventKind::NetworkServiceFirstSeen`: a payload below 3 that has a `NetworkFirstSeen` entry gets the same enabled flag and criticality copied to the service kind when it has none.
- `ConfigureCommand::SetWatchPaths(WatchGuard { system_files: Option<SystemFileWatch>, system_file_changed: Option<KindSetting>, excluded_mode: Option<ExcludedMode>, system_file_exclusions: Option<ExclusionList> })` is appended after `SetSettings` (the last two fields were added later, serde-defaulted). A `None` (or absent) field keeps the stored value; the result is validated like `SetSettings` and the response is `Response::Settings` with the stored settings. It is the only way to change `system_files`, to turn `SystemFileChanged` off or lower it (`Notify` -> `Event` included), to change the `SystemFileChanged` exclusion list (an empty list removes it) or to change `excluded_mode` while that list is non-empty.
- `SetSettings` sets kinds, throughput thresholds, the first-seen options, `excluded_mode` and the exclusions of every kind, with the system file exceptions below. A request whose `system_files` differ from the stored ones is refused `BadRequest` (`PATHS_NEED_SET_WATCH_PATHS`), as is one that turns `SystemFileChanged` off or lowers it (`SILENCING_SYSTEM_FILES_NEEDS_SET_WATCH_PATHS`), for every caller; turning it on or raising it is accepted. Likewise any add, remove or pattern edit on the `SystemFileChanged` exclusion list (`SYSTEM_FILE_EXCLUSIONS_NEED_SET_WATCH_PATHS`), and any `excluded_mode` change while the stored or requested settings exclude anything from `SystemFileChanged` (`EXCLUDED_MODE_NEEDS_SET_WATCH_PATHS`), is refused `BadRequest` and goes through `SetWatchPaths`. Excluding system file changes hides tampering as much as silencing the kind does, and switching to `Ignore` would drop them. The refusal is by content because, on Linux, the polkit action is chosen from the command name (`SetSettings` maps to the local-setting action, `SetWatchPaths` to `auth_admin`), so classifying a `SetSettings` request by what it carries cannot demand administrator approval. An old client that sends the stored paths, `SystemFileChanged` setting and exclusions back unchanged keeps working.
- Consent, both platforms: `SetSettings` is `ConsentClass::LocalSetting` (polkit `dev.arcaneuplink.configure-egress` on Linux) and `SetWatchPaths` is `ConsentClass::Privileged` (elevated administrator or SYSTEM on Windows, polkit `auth_admin` on Linux) whatever it carries. A Windows refusal of `SetWatchPaths` caused only by silencing `SystemFileChanged` carries `NEEDS_ELEVATION_TO_SILENCE_SYSTEM_FILES`, which names the kind. `ConsentPolicy::event_settings_class` still classifies a path change or silencing `SystemFileChanged` as `Privileged`, behind the `BadRequest` refusal.

## Storage settings

- `agent` pillar: `ReadCommand::Storage`, `ConfigureCommand::SetStorage(StorageSettings)` and `Response::Storage(StorageSettings)`, appended after the existing variants. Persisted under `settings_key("agent", "storage")`.
- Units and bounds (`validate()` returns `BadRequest`, values are never clamped): `detailed_history_hours` 1-168 (default 24), `minute_history_days` 1-365 (14), `hourly_history_days` 30-1825 (365), `event_log_days` 7-365 (90), `max_database_gb` 1-64 (4, GiB). Ordering invariant: detailed <= minute <= hourly. Older payloads decode with defaults for missing fields.
- `SetStorage` is `ConsentClass::Privileged` (elevated or SYSTEM on Windows): a shorter window or smaller cap deletes every user's history. `Storage` is a plain `Read`.
- Applied by `StoreMaintenance`, which reads the settings on every retention pass and also runs one pass as soon as `SetStorage` succeeds. Stored values that fail validation load as the defaults. Sampling frequency is separate (`resources` `SetSettings`, `sample_interval_ms`, at most `MAX_SAMPLE_INTERVAL_MS`). `resources`, `network` and `installs` settings refuse values over their bounds with `BadRequest` and clamp stored ones on load.

## Throughput watch

- `EventKind::NetworkFirstSeen` (id `network_first_seen`) is an app's first connection and `EventKind::NetworkServiceFirstSeen` (id `network_service_first_seen`) is a service's (`AppRef::is_service`: hosted Windows services, or a systemd `.service` unit). Both default to Notify. Append-only: rows stored before the split keep `network_first_seen` and their title; they are not reclassified.
- `AppRef.system_process` (serde default `false`) is set only by live attribution. `EventSettings.network_first_seen` (`ignore_system_apps`, `ignore_system_services`, both default `true`, serde-defaulted, no schema bump) makes the hub drop `network_first_seen` and `network_service_first_seen` drafts from system processes; dropped drafts are never back-filled.
- `EventKind::NetworkThroughput` (id `network_throughput`, enabled, criticality Notify) fires when one app's combined transmit plus receive rate rises above `EventSettings.network_throughput.combined.threshold_mbps`. Only the upward crossing is an event.
- Unit: the setting is megabits per second (10^6 bits), default 1000 for combined (inbound and outbound 500, all enabled), bounds 1-100000 on enabled directions; a legacy single `threshold_mbps` decodes as the combined threshold; `validate()` refuses values outside and never clamps. `AppTraffic` rates and `BandwidthThreshold.bps` are bytes per second, so `ThroughputWatch::bytes_per_sec(direction)` is `mbps * 125_000`. Event fields `observed_mbps` and `threshold_mbps` carry one decimal.
- `BandwidthThreshold.source` and `ActivityEvent::BandwidthThresholdCrossed.source` are a `ThresholdSource` (`Rule`, the default, or `EventWatch`; older payloads decode as `Rule`). The alert engine ignores `EventWatch` crossings and the events adapter ignores `Rule` crossings, so the two consumers never see each other's thresholds.
- Dedup key `thr:<app identity id>` with the hub's default 10 minute window.
- Exclusions: `EventSettings.exclusions: BTreeMap<EventKind, ExclusionList>`. An `ExclusionList` is a list of `EntityExclusion { app_identity_id (the key), label, exe_path (the detail), pattern: Option<String> }`, one entry per key; the serialized names are those of the earlier app-only exclusion. Serde-defaulted, not written when empty, empty lists dropped at decode; no `EVENT_SETTINGS_SCHEMA` bump and no `PROTOCOL_VERSION` bump (stored and wire payloads without the fields decode with none). Every kind supports exclusions: `EventKind::exclusion_subject()` names what is excluded (`ExclusionSubject`: App, Service, Package, Device, Target, Component, Path, Release, Action, Source) and `ExclusionKey::of` derives the entity and its path subject from a draft (agent) or a stored record (app), so both sides match the same text.
- Matching: an entry with a `pattern` is one regex, matched unanchored unless it anchors itself, against the event's `ExclusionKey::subject`; there is no field selector. Subjects: apps the program path, followed by `|<service>` when the event names the service the program runs; services `<program path>|<service name>`; packages the install location, else the package key; devices the device id; targets the target address (events recorded before they carried it have none, so a pattern never matches them); components the component name; system files the event path; releases `arcane-uplink/<version>`; entity actions `<action>/<target>`; kinds from a newer agent the event path, else the kind id. A legacy entry without a `pattern` keeps matching the entity whose key equals its `app_identity_id` until it is edited. The default pattern `ExclusionPattern` generates is anchored and escaped, with `(?i)` on Windows paths, and a version directory between the application root and the binary becomes a single-segment wildcard, so an exclusion survives an update into a new version directory. `ExclusionMatcher` compiles every pattern when settings are set (`set_settings`), never per event; an entry whose stored pattern cannot compile is skipped so settings still load.
- Limits (`validate()`, all `BadRequest`, never clamped): more than `MAX_EXCLUSIONS` (256) entries per kind or `MAX_TOTAL_EXCLUSIONS` (1024) in total; patterns whose estimated memory (`CompiledPattern::cost`) passes `MAX_EXCLUSION_COMPILED_BYTES` (64 MiB) together; a new entry on an `EventKind::Other` (`check_added_exclusions`, so stored ones survive); a duplicate key (`Duplicate`) or pattern (`DuplicatePattern`); an empty, control-character or over-512-byte key; the shared `UNKNOWN_PROCESS_ID`; a label over 256 bytes; a path over `limits::MAX_PATH_BYTES`; a pattern that is empty (`PatternEmpty`), over 512 bytes (`PatternTooLong`), not a valid regex (`PatternInvalid`) or compiling past the size limit (`PatternTooComplex`). Append-only: a kind may opt in later, none may opt out while stored settings can hold its entries.
- `EventSettings.excluded_mode: ExcludedMode` (serde-defaulted, not written at the default). `Log` (the default) keeps an excluded event but caps it at `Criticality::Log`, so it is listed, never unread, and raises no toast or alert. `Ignore` drops the draft before dedup, storage, streaming and routing. Dropped drafts are never back-filled and stored rows are kept. Both modes apply to every kind.
- Consent: exclusions and `excluded_mode` travel in `SetSettings` (`ConsentClass::LocalSetting`), except the `SystemFileChanged` list and a mode switch while it is non-empty, which go through `SetWatchPaths` (see the Event criticality section above). The audit line records `exclusions <kind id> +added -removed` counts only. The app and agent ship together: an app without the new fields would send `SetSettings` without them and clear the stored patterns and reset the mode.

## Arcane Uplink service change

- `EventKind::AgentServiceChanged` (id `agent_service_changed`, label "Arcane Uplink Service Change", default `Log`) covers agent lifecycle, a lost and restored app connection, and service warnings or errors such as a filling queue or a degraded part. It is grouped with the other Arcane Uplink kinds (the group label is "Arcane Uplink"; the `Updates` variant names and ui keys are unchanged). Appended without an `EVENT_SETTINGS_SCHEMA` or `PROTOCOL_VERSION` bump: settings without the kind fall back to `KindSetting::default_for`, and an older peer decodes the id as `Other`.
- Fields, all bounded (`events::field`): `service_status` (one of `field::SERVICE_STATUSES`: `started`, `stopping`, `restarting`, `paused`, `resumed`, `privilege_changed`, `connection_lost`, `degraded`, `recovered`), `reason`, `component`, `since_ms`, `duration_ms`. No free text.
- Degraded and recovered come from the agent's service health monitor (`events/service_health.rs`), which polls collector health every 10 s: `component` is the collector name, `reason` is `degraded` or `unavailable` (the collector's reason text is not copied), degraded carries `since_ms`, recovered carries `since_ms` and `duration_ms` (the first and last degradation it covers). Degraded after 3 bad samples, recovered after 6 good; `Unsupported` is a good sample; `Starting` and `Unavailable` "not started" / "stopped" are ignored for 60 s after start or resume; no degraded event is emitted before `STARTUP_DELAY_MS` (5 min) after start or resume, because collectors report warm-up as degraded: a component good again by then emits nothing (no recovered event either), one still bad emits a single degraded event with `since_ms` at its first bad sample; nothing is sampled while paused or once shutdown begins. At most one degraded event per component per 30 minutes, plus one escalation from degraded to unavailable; held-back flaps are counted into the next recovered event or reported when the window ends. Dedup key `svc-health:<component>:<degraded|unavailable|recovered>:<since minute>`.
- `agent` pillar: `ConfigureCommand::ReportConnectionLoss(ConnectionLossReport { lost_at_ms, restored_at_ms, reason })` is appended after `RefreshGeoip`, replying `Response::Ack`. `ConnectionLossReason` is `Closed`, `HandshakeFailed`, `Timeout`, `AccessDenied` or `Other`. `ConsentClass::LocalSetting`. No `PROTOCOL_VERSION` bump.

## Network apps list

- `network` pillar: `ReadCommand::Apps { query: EventQuery }` and `Response::Apps(Vec<AppRef>)`, appended after the existing variants. A plain `Read`.
- Returns every app with at least one 1-minute flow bucket inside the query range (idle apps with no flows in range are omitted), ordered by display name then id, capped at the query limit. Display name is the Windows service, else the executable file name, else the systemd unit, else the id. `pid` is always `None`.
- The shared unknown-process identity is included and labelled `Unknown process` (no `exe_path`), so its traffic stays selectable.

## Agent restart

- `agent` pillar: `ConfigureCommand::Restart`, appended after `SetStorage`. No `PROTOCOL_VERSION` bump: an appended variant leaves every earlier one decoding unchanged.
- Replies `Response::Ack`, then after `RESTART_DELAY` (500 ms) requests an orderly stop through the host's `shutdown::ShutdownSignal`. The connection drops after the reply; the UI reconnects.
- Exit status 75 (`shutdown::RESTART_EXIT_CODE`): the Windows service reports `ServiceSpecific(75)` with `Stopped`, the systemd and console hosts exit 75. The service manager's restart-on-failure policy brings the agent back; the console host does not restart.
- `ConsentClass::LocalSetting`: it changes no setting, and `updates` `Install` already lets any interactive user restart the agent. A host that wires no stop hook refuses it with `Unimplemented`.

## GeoIP downloads

- `agent` pillar, not `network`: the network pillar's command enums are matched exhaustively by both OS backends in `uplink-collectors`, and the provisioner lives in the agent. Appended variants: `ReadCommand::Geoip` after `Storage`, `ConfigureCommand::SetGeoipDownload { enabled: bool }` and `ConfigureCommand::RefreshGeoip` after `Restart`, `Response::Geoip(GeoIpView)` after `Storage`. No `PROTOCOL_VERSION` bump.
- `GeoIpView { download_enabled: bool, status: GeoIpStatus }` (`#[serde(default)]`; a missing `download_enabled` reads as `true`). `GeoIpStatus` is the `network` type also carried by `NetworkCapabilities::geoip`.
- `SetGeoipDownload` persists `{ download_enabled }` under `settings_key("agent", "geoip")`, then applies it to `GeoIpProvisioner`; turning downloads on checks the databases at once. It replies `Response::Geoip` with the applied setting and the current status. At startup the stored value decides, unless the host turned unattended downloads off (`RuntimeConfig::geoip_download` false), which a stored value never overrides. Absent or unreadable, downloads are on.
- `RefreshGeoip` downloads whatever the setting says and replies at once with `status: Updating`. The outcome (`Present`, `UpdateFailed`, ...) arrives as `network` `Event::CapabilitiesChanged` on `Topic::Activity` and in `Read(Capabilities)`. A database installed less than `MANUAL_REFRESH_MIN_AGE` (10 minutes) ago is kept, so repeated requests do not repeat the download; an unreadable database is always replaced.
- Both commands are `ConsentClass::LocalSetting` (polkit `dev.arcaneuplink.configure-egress` on Linux). `Read(Geoip)` is a plain `Read`. A host that wires no provisioner answers all three with `Unimplemented`.

## Database compaction

- `agent` pillar, appended: `ReadCommand::Compaction` after `Geoip`, `ConfigureCommand::CompactStore` after `ReportConnectionLoss`, `Response::Compaction(CompactionView)` after `Geoip`. No `PROTOCOL_VERSION` bump. Wire bytes pinned in `crates/uplink-proto/tests/agent_compaction_frames.rs`.
- `CompactionView { file_bytes: Option<u64>, reclaims_free_space, running: Option<CompactionProgress { phase, started_at_ms }>, last: Option<CompactionRun { trigger, finished_at_ms, outcome }> }`, `#[serde(default)]`. `CompactionPhase`: `Waiting`, `Checking`, `Compacting`, `Finishing`. `CompactionTrigger`: `Startup`, `Request`. `CompactionOutcome`: `Compacted { bytes_before, bytes_after, took_ms }`, `TooLarge { file_bytes, limit_bytes }`, `LowDisk { needed_bytes, available_bytes: Option<u64> }`, `Failed { message }` (`message` is for the log, never shown). Every variant exists from the start.
- `CompactStore` replies at once with the compaction running (`Waiting`); a request while one runs replies with the running one. Progress and outcome are read by polling `Read(Compaction)`. `ConsentClass::Privileged` (polkit `configure` on Linux); `Read(Compaction)` is a plain `Read`. A host that wires no store answers both with `Unimplemented`.
- Store: `uplink_store::compact::Compactor` runs `PRAGMA auto_vacuum = INCREMENTAL` (when not already) and a full `VACUUM` with the WAL checkpointed before and after. It needs `FREE_SPACE_FACTOR` (2) times the file free on the database volume and one times the file free in the system temp directory (where SQLite builds the `VACUUM` copy, often RAM-backed on Linux), else `LowDisk`. At agent start `Store::open_with_compaction` converts a store without incremental auto-vacuum after migrations and before readers or the writer start, when the file is at most `STARTUP_MAX_FILE_BYTES` (256 MiB); a skip or failure never fails startup. On request it runs on the writer thread between batches (`StoreWriter::run_exclusive`, crate-private); writes queued meanwhile wait and commit after it.
- Health: `MaintenanceHealth` records the compaction window; a maintenance pass that overlapped it is not reported as slow. A failed compaction is shown in the Data storage tab, not as service health.

## Paged alerts

- `alerts` pillar: `ReadCommand::AlertsPage(AlertPageRequest)` and `Response::AlertsPage(AlertPage)`, appended after the existing variants; `PROTOCOL_VERSION` is unchanged and `ReadCommand::Alerts` / `Response::Alerts` keep their behaviour. A plain `Read`; an agent that predates it refuses the command as unsupported.
- `AlertPageRequest { filter: AlertFilter { state, unacknowledged_only, text }, range, offset, limit }`: alerts fired in `range`, newest first (`fired_at DESC, id DESC`), `limit` clamped to 1-200 (`MAX_ALERT_PAGE`). Every field but `range` decodes to its default when absent.
- `AlertPage { records, total, unfiltered_total }`: `total` counts every alert matching the whole filter, `unfiltered_total` those matching range and state only (acknowledged ones included). An offset past the end returns no records and the same totals.
- `text` is matched by the agent: every whitespace-separated term must appear, ignoring case, in the summary, rule name (the rule id once the rule is deleted), severity, state label ("Active" or "Cleared"), acknowledging account, dedup key or a detail value.

## Bulk alert commands

- `alerts` pillar, appended after `UnsnoozeAlert`: `ConfigureCommand::AcknowledgeAlerts { alert_ids }`, `SnoozeAlerts { alert_ids, until_unix_ms }`, `UnsnoozeAlerts { alert_ids }`, and the filter-based `AcknowledgeMatching { filter: AlertFilter, range }`, `SnoozeMatching { filter, range, until_unix_ms }`, `UnsnoozeMatching { filter, range }`. Appended `Response::BulkResult(BulkAlertResult { done: u32, failed: Vec<BulkAlertFailure { alert_id, reason }> })`. No `PROTOCOL_VERSION` bump; the single-alert commands keep their behaviour and still answer `Ack`.
- All six are `ConsentClass::LocalSetting`, the class of the single-alert commands.
- An id list holds at most `MAX_BULK_ALERT_IDS` (500) ids; a longer list is refused whole with `BadRequest`. Duplicate ids count once. The app sends one id as the single-alert command and longer lists in chunks of 500.
- The filter-based commands cover the firing alerts that `ReadCommand::AlertsPage` with the same `filter` and `range` lists (free text included), resolved under the alerts configuration lock when the command runs. A `filter.state` of `Resolved` selects nothing. There is no limit.
- A snooze end time not in the future refuses the whole command, as for `SnoozeAlert`. Otherwise each alert is reported like the single-alert command: a missing id fails with "That alert no longer exists.", acknowledging a resolved alert fails with "That alert has already cleared.", and `failed` is sorted by id.
- Every changed alert's update and its `actions_log` audit row (same kind and context as the single-alert command, one row per alert) commit in one store transaction, followed by the engine's suppression for each alert's dedup key.

## Route change history

- `agent` pillar: `StorageSettings::path_history_days` (default 90, range `PATH_HISTORY_DAYS` 7-365) is appended after `event_log_days`. The struct is `#[serde(default)]`, so stored settings and older clients without the field read 90. No `PROTOCOL_VERSION` bump. The agent's retention pass deletes `reachability_events` rows of kind `path_changed` older than the window. Other event kinds follow `event_log_days`.
- `reachability` pillar: `ReachabilityEvent::PathChanged` gains `baseline_labels` and `observed_labels: Vec<Option<HopLabel>>`, appended after `observed`, parallel to `baseline` and `observed` (same length and TTL order; `None` for a silent hop or one with nothing resolved). Both are `#[serde(default, skip_serializing_if = "Vec::is_empty")]`, so rows and clients from before the change decode them as empty. `HopLabel { rdns, asn, as_name, country }` is the trimmed `HopEnrichment` as known when the route changed; it is never back-filled. No schema change: the labels live in `event_json`.

## Reachability probe detail retention

- `agent` pillar: `StorageSettings::probe_detail_days` (default 30, range `PROBE_DETAIL_DAYS` 1-365) is appended after `path_history_days`. The struct is `#[serde(default)]`, so stored settings and older clients without the field read 30. No `PROTOCOL_VERSION` bump.
- Store: the agent's retention pass deletes `probe_runs` older than the window (their `hops` go with them through the foreign key cascade) in batches of 2000, and `reachability_events` of every kind except `path_changed` older than `event_log_days`. An `endpoint_down` with no later `endpoint_recovered` for its target is kept while it is unresolved. When the database is over its size cap, `probe_runs` is trimmed oldest first after `samples_raw` and before the rollups. Migration `0013_probe_runs_started_index.sql` adds the index the time delete uses.

## Network connection history retention

- `agent` pillar: `StorageSettings::network_history_days` (default 14, range `NETWORK_HISTORY_DAYS` 1-90) is appended after `max_database_gb`. The struct is `#[serde(default)]`, so stored settings and older clients without the field read 14. No `PROTOCOL_VERSION` bump.
- Store: the agent's retention pass runs `NetworkRepo::prune_flows`, deleting `network_flows_1m` buckets older than the window in chunks of 5000 rows (`app_identity` rows stay). When the database is over its size cap, `network_flows_1m` is trimmed oldest first after `rollup_1m` and before `rollup_1h`. No migration: `idx_network_flows_1m_bucket` serves the delete.

## Network map history queries

- `ReadCommand::MapSnapshot { query: MapSnapshotQuery { at_unix_ms, window_ms, limit } }` returns `Response::MapSnapshot(MapSnapshot { at_unix_ms, window_ms, flows, total_endpoints, truncated, oldest_unix_ms })`. `clamped()` limits `window_ms` to 60,000..=3,600,000 and `limit` to 1..=2,000 (`MAP_SNAPSHOT_LIMIT`). Flows cover stored 1-minute buckets in `[at - window, at)`, ordered by bytes then connections; geo and ASN are the stored values; `direction` is Unknown, `pid` and `idle_secs` are `None`, `tx_bps`/`rx_bps` are the window average, unknown bytes stay `None`, `last_seen` is the last bucket's end. Rows without a remote address or port are skipped.
- `ReadCommand::MapActivity { query: MapActivityQuery { range, max_points } }` returns `Response::MapActivity(MapActivity { bucket_ms, points, oldest_unix_ms })` with `ActivityPoint { bucket_start_unix_ms, bytes: Option<u64>, entries }`. `bucket_ms` is the smallest whole number of minutes that keeps the range within `max_points` (default 200, clamped to 1..=1,000); buckets start at the range start and empty ones are included; `entries` counts distinct flows, including unplaced ones.
- Both are read-tier commands. The degraded fallback route refuses them with the existing "history is recorded by the agent" message.

## Unsupported collector health

- `uplink_core::collector::CollectorHealth::Unsupported { reason }` is appended after `Unavailable`, with the `CollectorHealth::unsupported(reason)` constructor and `CollectorHealth::is_fault()` (true only for `Degraded` and `Unavailable`). It means part or all of a collector is not supported on this host by design (OS edition, kernel, agent build, no system certificate store) and lasts until the host changes. Real faults stay `Degraded` or `Unavailable`, even when they last; `reason` always says what is missing and why. Existing variants serialise unchanged. Like `Starting`, a peer built before the variant cannot decode it; app and agent ship together, so there is no `PROTOCOL_VERSION` bump.
- Consumers: the service health monitor counts `Unsupported` as a good sample, so it never emits an Arcane Uplink Service Change degraded event; the Settings > Service glyph shows it neutral as "Not supported here: <reason>"; the tray problem count uses `is_fault()`. `AlertInput::CollectorHealth` carries it unchanged and no alert rule kind matches collector health.
- `installs/common/source.rs`: `PackageSource::degraded_by_design(&self) -> bool` is appended with a default of `false`. It is asked only after `detect()` reported `SourceAvailability::Degraded`; the OS collectors report a source that answers `true` as `Unsupported` unless another source has a fault. `SourceAvailability` and the Software page are unchanged.
- Producers: `host_changes` with no sources on the platform; `updates.https` when no HTTPS client can be built; `installs.linux` when dnf history is compiled out (`rusqlite` feature off) or its schema version is unknown (an unreadable database stays `Degraded`); `installs.windows` when `PackageManager` is not registered (`REGDB_E_CLASSNOTREG`); `network.linux` when eBPF is blocked by the kernel, privileges or build, or an optional hook is missing (a flow source that failed to start or persistence errors stay `Degraded`). An eBPF hook on its kprobe fallback is a working mode and no longer appears in `NetworkCapabilities::degraded_reason`.

## Incident analysis

- `reachability` pillar: new types `IncidentAnalysis`, `HopEvidence`, `CauseBasis`, `HopRole`, `AnalysisCaveat` and `HopBlameRecord`. Caveats are enum values so the wording lives in the app and reports, not on the wire.
- Appended variants: `ReadCommand::IncidentAnalysis { target_id, kind, ts_unix_ms }` and `ReadCommand::HopBlameHistory { target_id, address, ttl, query }` after `IncidentReport`, `Response::IncidentAnalysis(Option<IncidentAnalysis>)` and `Response::HopBlameHistory(Vec<HopBlameRecord>)` likewise. No `PROTOCOL_VERSION` bump. Both are plain `Read`: the analysis carries addresses and ASNs that `Events` and `RollingHops` already show a `Read` caller and nothing from a service check.
- `IncidentAnalysis` is `None` for an incident recorded before analysis existed or of a kind that names no hop; callers show "no evidence recorded" and never rebuild it from runs, which are pruned earlier than events.
- `HopBlameHistory` names a hop by `address`, or by `target_id` plus `ttl` for a hop that never answered. A request naming neither is `BadRequest`; `query.limit` is clamped to `MAX_EVENTS_LIMIT`. `target_name` is the configured name, or the id once the target is removed.
- The engine snapshots the analysis when the incident fires (`HopPathAnalyzer::ingest_analysed`) and stores it in `reachability_incident_analysis` (migration `0014`), keyed by the same `(target_id, kind, ts_unix_ms)` triple as the event, with no foreign key. Retention mirrors `reachability_events`: rows older than `event_log_days` go, except the analysis of an `endpoint_down` that is still unresolved. A failed analysis write counts as a persist failure like a failed event write.

## Entity actions (`actions` pillar)

- `crates/uplink-proto/src/actions.rs`, `PILLAR = "actions"`, topic type `NoTopic`. The only pillar with an `Act` namespace: `Command { Read(ReadCommand), Configure(ConfigureCommand), Act(ActRequest) }`. `ReadCommand { Capabilities, Job { id }, WatchedJob { token } }`, `ConfigureCommand { CancelJob { id }, CancelWatchedJob { token } }`, `Response { Capabilities, Job(JobView), WatchedJob(Option<JobView>), Ack }`. Append-only like every pillar file; optional fields carry `#[serde(default)]`. No `PROTOCOL_VERSION` bump: an older agent answers `UnknownPillar`, which the app maps to "Update the Arcane Uplink service to use this".
- `ActRequest { command: ActCommand, watch: Option<WatchToken>, origin: ActOrigin }`. `ActCommand` is `KillProcess`, `ControlService`, `DeletePaths` (always permanent), `FindLockHolders`, `ForceDelete`, `MeasureTree` and `ListDeletedOpenFiles` (Linux). `ActCommand::class()` is `Inspect` for `FindLockHolders`, `MeasureTree` and `ListDeletedOpenFiles`, `Change` for the rest. Process targets carry `ProcessStart::{EpochSeconds, NativeTicks}` so the start-time unit is never guessed.
- Limits (`actions::MAX_*`, checked by `ActCommand::check_limits` in the app, the UAC helper and the agent): 256 paths, 64 processes and 64 services per force delete, 4096-byte paths, 512-byte names, measure depth 1-3 and at most 200 top files, 5000 measured nodes, 100 failures per report.
- Dispatcher: `dispatch::ACT_PILLARS` is `["actions"]`. An `Act` request for any other pillar, and every `Act` subscription, is refused before lookup as before. For `actions` the body is decoded, the tier derived and compared (`TierMismatch`), then `Authorizer::authorize_act(peer, class)`: Windows requires SYSTEM or an elevated administrator for both classes; Linux asks polkit for `dev.arcaneuplink.inspect` (`Inspect`) or `dev.arcaneuplink.act` (`Change`), both `auth_admin_keep`. `CancelJob` and `CancelWatchedJob` are `ConsentClass::LocalSetting`.
- Jobs (`uplink-agent/src/actions/`): every `Act` becomes a job owned by the caller's account (SID or uid). At most 4 running jobs per machine and 1 running `Change` job per account (`Busy`). The first reply waits up to 2 s, so quick actions return finished. `Read(Job)` and `CancelJob` for an unknown, expired or foreign id answer the same `BadRequest` "That action has finished or is not yours." Finished jobs are kept 10 minutes. Agent shutdown cancels running jobs and audits them as cancelled.
- Refusals after a successful decode (`Unsupported`, `TooMany`, `Protected`, `NeedsAcknowledgement`, `Busy`) are answered as a finished `Failed` job, so the reason is read like a result. The policy (`uplink_core::entity_policy`) runs on every deleted path and every stopped service in the request; inspected paths only need a valid absolute shape. Executors re-check what they resolve through the `TargetGuard` in `ExecRequest` (final paths, live process facts).
- Watch tokens: 32 lowercase hex from the OS CSPRNG, accepted only inside an `Act` request. The agent stores `sha256(token)`; a token binds at most one job, a second `Act` with a used token is `BadRequest` and runs nothing. `Read(WatchedJob)` answers `None` for an unknown token; `CancelWatchedJob` always answers `Ack`. `ActOrigin::UacHelper { requested_by }` is recorded, never trusted.
- Executor seam: `actions::EntityExecutor { capabilities(), run(ExecRequest, ProgressSink, CancelToken) }`. Until an OS executor is wired every build uses `NullExecutor` (`Unsupported`).
- Audit: `actions_log` rows with `rule_id` NULL and `action_kind` `entity.kill_process`, `entity.service_stop|start|restart`, `entity.delete`, `entity.force_delete`, `entity.lock_holders`, `entity.measure` or `entity.deleted_open_files`. `Change` jobs write a `started` row before they run; every job writes a `finished` row. The `outcome` column holds succeeded or failed only, so a `started` row is stored as succeeded and a cancelled job as failed with `Cancelled.`; `context_json` carries `job_id`, `phase`, `outcome`, `class`, `caller { sid|uid, pid, account, elevated, image, image_is_agent }`, `origin`, `requested_by`, `targets` (at most 50, each at most 4 KiB), `acknowledged_warning` and `counts`. The alerts `ActionsLog` read returns `notify` rows only.
- The local REST API does not expose the pillar; the app's degraded fallback answers it with the agent-only message.
- Windows per-action UAC helper: `crates/uplink-proto/src/elevated.rs` holds the request envelope (`ElevatedEnvelope { version: 1, kind: action | volume_scan, created_at_ms, requested_by { sid, pid }, body }`, unknown top-level fields refused), the request file name shape, the 64 KiB, 120 s and 5 s limits and `HelperExit` (0 and 10-16; 17-19 reserved for the scan). The app writes it (`uplink-app/src/platform/elevated_request.rs`), `uplink-agent elevated-action` validates and submits it with `ActOrigin::UacHelper`.

## Entity action events

- `EventKind::EntityAction` (id `entity_action`, label "Arcane Uplink action", grouped with the Arcane Uplink kinds, default `Event`: unread, no notification). Appended without an `EVENT_SETTINGS_SCHEMA` or `PROTOCOL_VERSION` bump, like `agent_service_changed`.
- One event per finished job, dedup key `entity:<job id>`. Fields (`events::field`): `action` (one of `field::ACTIONS`), `outcome` (`succeeded`, `failed`, `cancelled`), `account` (resolved by the agent, the raw SID or uid when the lookup fails), `target` (process or service name, or the file or folder name only - never a full path), `items`, `bytes`, `reason` (failure message, at most 300 bytes), `approval` (`uac_prompt` only when the helper declared itself and the agent verified the peer image is its own executable, `elevated_app` for other elevated Windows callers, `polkit` on Linux, `system` for LocalSystem or root) and `requested_by` (only when the declared requesting SID differs from the caller). `path` is never set.
- `Inspect` jobs are recorded at most at `Log` through `EventDraft::with_criticality_cap`; the kind setting still applies (a disabled kind records nothing).
