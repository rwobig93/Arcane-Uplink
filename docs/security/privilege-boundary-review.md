# Privilege boundary security review (item 4-3)

Static review of `uplink-agent` as a local privilege-escalation and abuse target, plus the IPC
surface, privileged operations, data paths, untrusted input handling and supply chain around it.
Date: 2026-09-15. Method: source review plus targeted `cargo test` and greps. No elevated
operation was performed (no service install, no driver load, no live polkit prompt).

Audience: agents and maintainers. Every finding carries a severity, whether it is reachable by an
unelevated local user or only by a local administrator, a `file:line` pointer, and a recommended
fix. This review reports fixes as recommendations; it does not implement them. The only code added
is a boundary test (`crates/uplink-agent/tests/act_tier_surface.rs`).

Status note (2026-12-01): the desktop UI is now the iced app (`crates/uplink-app` over
`crates/uplink-host`); the Tauri host it replaced (`ui/src-tauri`, the React frontend, its
capability files and `command_acl.rs`) no longer exists. Pointers into `ui/` in the dated
sections below are kept as the record of what was reviewed at the time and resolve only in git
history. Where the boundary itself changed, the relevant section carries a status line. The
agent-side findings are unaffected.

## Trust boundaries

| # | Boundary | Who is on the low side | Enforced by | State |
|---|---|---|---|---|
| B1 | UI process -> agent (Windows named pipe `\\.\pipe\arcane-uplink`) | any interactive local user | pipe DACL + `PIPE_REJECT_REMOTE_CLIENTS` + token impersonation (`crates/uplink-proto/src/transport/windows.rs:175`, `crates/uplink-proto/src/transport/policy.rs:47`) | holds |
| B2 | UI process -> agent (Unix socket `/run/arcane-uplink/agent.sock`) | members of group `arcane-uplink` | socket mode 0660 + `SO_PEERCRED` + start-time pinning (`crates/uplink-proto/src/transport/unix.rs:85`, `:131`) | holds |
| B3 | Request tier -> privileged operation | any admitted client | authorisation middleware before dispatch (`crates/uplink-agent/src/dispatch.rs:241`) | holds; on Windows every `Configure` command also passes a three-class consent gate - `Privileged` needs elevation, `Egress` an interactive user (item 20-13) - see F4 |
| B4 | Agent -> outside world (notifier HTTP, SMTP, probes) | any `Configure`-tier caller; on Windows any interactive local user with no elevation since item 20-13 | shared egress guard (`crates/uplink-core/src/net_guard/`), probe volume bounds (`reachability/common/limits.rs`), and a consent gate refusing non-interactive and unidentified callers (`reachability/consent.rs`) | F2, F3 fixed; F4 decided (item 20-13 residual accepted) |
| B5 | Agent secrets -> any reader | any `Read`-tier caller, any local user with DB read access | keyring / 0600 file + write-only IPC contract (`crates/uplink-proto/src/alerts.rs:10`) | holds; error strings are URL- and token-free, see F1 |
| B6 | Agent data dir / logs -> other local users | any local user (Windows), group members (Linux) | directory ACL/mode (`crates/uplink-agent/src/secure_dir.rs:32`) | restricted to SYSTEM/Administrators (Windows) and `0700` (Unix); packaging lags, see M1 |
| B7 | Agent binary/bytecode integrity | local administrator / service manager | embedded eBPF object, quoted service ImagePath | holds except the eBPF env override, see M2 |
| B8 | UI decisions -> agent | the UI process, unprivileged unless the user relaunched it elevated on Windows | agent re-derives tier and re-authorises every request | holds, see "Verified clean"; an elevated UI passes the `Privileged` class, see "Elevated desktop app" |
| B9 | Agent -> release host (manifest + package download) | the release server and the network path; no IPC caller chooses the destination | compile-time `MANIFEST_URL`, HTTPS only, asset URL must equal `<RELEASE_BASE_URL>v<V>/downloads/<asset>` (`crates/uplink-agent/src/updates/checker.rs`) | added 2026-09-21, see "In-app updates" |
| B10 | Release package -> code the agent runs as SYSTEM / root | whoever can publish a release | sha256 + minisign against the embedded key `packaging/updater/updater.pub` (`updates/verify.rs`), signed file name must name the expected asset | added 2026-09-21, see "In-app updates" |
| B11 | Windows: verified package -> SYSTEM-launched NSIS installer -> relaunched UI per session | any interactive user (may request the install, item 12-7) | SYSTEM/Administrators-only staging dir, locked handle + re-hash before launch, UI relaunch only as the recorded session's own user (`updates/install_windows.rs`, `updates/relaunch_windows.rs`) | added 2026-09-21, see "In-app updates" |
| B12 | Linux: agent account -> root update helper | the `arcane-uplink` service account | polkit rule scoped to start of one unit, helper re-verifies everything it installs (`updates/install_linux.rs`, `dist/linux/50-arcane-uplink.rules`) | added 2026-09-21; fails closed on Ubuntu 22.04, see "In-app updates" |
| B13 | Windows: unelevated app -> elevated consent helper (`uplink-agent elevated-consent`) | any process running as the interactive user | a fixed allow-list, the sha256 of the approved request pinned on the elevated child's command line, a 120 s freshness window, an elevation self-check and a name-shape check on the `--request` argument, all inside the elevated process (`crates/uplink-agent/src/consent/`) | added 2026-09-26, item 19-8; inert since 2026-09-28 (item 20-13: empty allow-list, performs nothing), removal planned; see "In-the-moment elevation consent" |
| B14 | Agent -> GeoIP host (DB-IP Lite database download) | the DB-IP server and the network path; an IPC caller chooses only whether and when, never the destination | compile-time `https://download.db-ip.com/free/` URL, HTTPS only, 256 MiB download cap, mmdb open + test lookup before install (`crates/uplink-enrich/src/updater.rs`, `crates/uplink-agent/src/runtime/geoip_provisioner.rs`) | added 2026-12-03; no checksum, see M3 and "GeoIP database downloads" |
| B15 | Windows: agent (SYSTEM) -> PawnIO kernel driver; unelevated app -> elevated PawnIO installer | the agent's own sampler thread only (no IPC command reaches it); the interactive user for the installer, through a UAC prompt | device ACL `D:P(A;;GA;;;SY)(A;;GA;;;BA)` from PawnIO's INF, `Privileged`-mode-only construction, module blobs pinned by SHA-256 before load, refusal under test signing or kernel debugging (`crates/uplink-collectors/src/resources/windows/cpu_die_temp.rs`); installer in the administrator-only install directory, launched with `runas` (`crates/uplink-app/src/platform/elevation.rs` `Elevation::run_elevated`) | added 2026-12-08, see "CPU package temperature through PawnIO" |
| B16 | Linux: system journal -> agent account (group `systemd-journal`) | any unit, process or user that writes to the journal; the agent only reads | `SupplementaryGroups=systemd-journal` in the unit, `journalctl` read-only with fixed match terms, only the fields of the five Reliability record kinds kept (`crates/uplink-collectors/src/installs/linux/reliability/`) | added 2026-12-08, see "System journal read access (Linux, 2026-12-08)" |
| B17 | App -> agent `Act` (`actions` pillar: end processes, control services, delete, inspect) | on Windows only SYSTEM or an elevated administrator token; on Linux any admitted caller who passes polkit `dev.arcaneuplink.act` or `dev.arcaneuplink.inspect` (`auth_admin_keep`) | `dispatch::ACT_PILLARS` allow-list, `Authorizer::authorize_act`, tier re-check in the service, entity safety policy on the request and on resolved targets, caller-owned jobs, single-use watch tokens, `actions_log` audit and `entity_action` events (`crates/uplink-agent/src/actions/`) | added 2026-12-13, see "Entity actions (Act tier)" |
| B18 | Linux: agent account -> root action helper (`uplink-agent act-helper`) | the `arcane-uplink` service account only | socket `/run/arcane-uplink-act.sock` mode 0600 owned by the account, `SO_PEERCRED` re-check, one bounded request, safety policy on the request and on resolved targets, the app's process re-verified and re-authorised with polkit by the helper as root, systemd sandbox with five capabilities (`crates/uplink-agent/src/act_helper/`, `dist/linux/arcane-uplink-act.socket`, `dist/linux/arcane-uplink-act@.service`) | added 2026-12-13, see "Root action helper (Linux)" |
| B19 | Windows: unelevated app -> per-action UAC helper (`uplink-agent elevated-action`) | any process running as the interactive user can write a request and raise the prompt; only an approved prompt starts the helper | path shape before any filesystem call, sha256 of the approved bytes pinned on the command line, 120 s freshness, exhaustive command allow-list, limits and safety policy inside the elevated process, single use through the agent's watch-token binding, no listener, 30 s watchdog (`crates/uplink-agent/src/elevated/`, `crates/uplink-app/src/platform/elevated_request.rs`) | added 2026-12-13, see "Per-action UAC helper (Windows)" |
| B20 | Windows: unelevated app -> elevated MFT scan helper (`uplink-agent elevated-scan`) | any process running as the interactive user can write a scan request and raise the prompt; only an approved prompt starts the helper, which then reads one internal NTFS volume raw | the B19 request checks with `kind` `volume_scan`, exact pipe name, volume GUID path and app pid shapes before any pipe or volume is opened, eligibility re-checked inside the elevated process, output-only pipe created first by the app (first instance, local clients only, DACL for the user and Administrators), both pid checks, identification-level SQOS on the helper side, untrusted-input frame reader in the app, 10 minute lifetime (`crates/uplink-agent/src/elevated/scan.rs`, `crates/uplink-osops/src/scan/ntfs/frame.rs`, `crates/uplink-app/src/features/resources/storage/fast_scan.rs`) | added 2026-12-13, see "Elevated MFT scan helper (Windows)" |

## Findings

Severity: critical / high / medium / low. "Unelevated" means a standard interactive user on
Windows or a member of `arcane-uplink` on Linux; "admin" means the operation already requires
root/Administrator or control of the service manager.

### F1 (high, unelevated) Notifier failures leak the channel secret into a `Read`-tier audit log

`NotifierError::Http` is built from `reqwest::Error::to_string()`
(`crates/uplink-agent/src/alerts/notify/webhook.rs:69`, `ntfy.rs:71`, and the shared `post_json`
used by Discord/Slack/Gotify at `webhook.rs:59`). reqwest's `Display` appends
`" for url ({url})"` (`reqwest-0.13.5/src/error.rs:300`). That string becomes
`ActionOutcome::Failed { reason }` (`crates/uplink-agent/src/alerts/notify/mod.rs:71`), is written
to `actions_log.failure_reason` by the dispatcher's audit path (`notify/mod.rs:236`), and is
returned to any client by `alerts ReadCommand::ActionsLog`
(`crates/uplink-agent/src/alerts/service.rs:453`), which is a `Read`-tier command
(`crates/uplink-proto/src/alerts.rs:43`, `:380`).

For `ChannelKind::Webhook`/`Discord`/`Slack` the URL *is* the secret
(`crates/uplink-proto/src/alerts.rs:224`), and Gotify puts the application token in the query
string (`crates/uplink-agent/src/alerts/notify/gotify.rs:53`). So one failed delivery persists the
secret in the SQLite store and hands it back over IPC - defeating the module contract that secrets
are "write-only over IPC ... reported back only as `ChannelView::secret_set`"
(`crates/uplink-proto/src/alerts.rs:10`). This is the "secret that can be read back" case.

Recommendation: strip the URL before stringifying (`reqwest::Error::without_url()`), or map to a
fixed shape (`kind` + `status` only). Send the Gotify token as the `X-Gotify-Key` header instead of
a query parameter. Redact `NotifierError::RemoteRejected { body }` to a length-capped, URL-free
excerpt (`webhook.rs:70`). Add a regression test asserting the secret never appears in
`actions_log` or in an `ActionsLog` response.

Status: **resolved 2026-09-15** (item 4-5). `NotifierError::http` maps transport failures through
`reqwest::Error::without_url()`, so only the fixed kind string survives; `RemoteRejected` now
carries the status code alone and the remote body is never read; the Gotify application token
moved from the query string to the `X-Gotify-Key` header
(`crates/uplink-agent/src/alerts/notify/{mod,sender,gotify}.rs`). Regression tests: per-notifier
`no_failure_message_contains_*` (webhook/gotify/ntfy) and
`alerts::service::tests::a_failed_notification_stores_and_returns_no_url_token_or_body`, which
asserts against both the stored `actions_log` row and the `Read`-tier `ActionsLog` response.

### F2 (high, unelevated on Windows / polkit-gated on Linux) SSRF from the privileged agent

`ConfigureCommand::UpsertChannel` + `SetChannelSecret` + `TestChannel`
(`crates/uplink-agent/src/alerts/service.rs:233`, `:283`, `:307`) let a `Configure`-tier caller set
an arbitrary URL/host and make the agent issue the request immediately. No scheme or destination
validation exists anywhere in `build_notifier` (`crates/uplink-agent/src/alerts/notify/mod.rs:153`).
The agent runs as LocalSystem (Windows) or as `arcane-uplink` with `CAP_NET_RAW`/`CAP_NET_ADMIN`
(Linux), so requests originate from a privileged process with host network position; loopback and
link-local targets (e.g. `http://127.0.0.1:<admin-port>`, `http://169.254.169.254/`) are reachable.
The remote response status and body are returned to the caller
(`crates/uplink-agent/src/alerts/notify/webhook.rs:70`), making this a semi-blind SSRF with an
oracle. SMTP (`notify/smtp.rs:52`) gives the same reach to arbitrary host:port, including
`SmtpTls::None` plaintext to an internal port.

Recommendation: validate notifier destinations - require `https` (allow `http` only for explicitly
opted-in hosts), resolve and reject loopback/link-local/private/bogon addresses unless the user
opts in per channel, cap redirects, and cap the echoed response body.

Status: **resolved 2026-09-15** (item 4-5). New `crates/uplink-agent/src/alerts/url_guard.rs`
holds the policy: `https` only, and every destination - IP literal or resolved DNS answer - is
classified against unspecified/loopback/private/link-local/CGNAT/unique-local/benchmarking/
documentation/multicast/broadcast/reserved ranges (IPv4-mapped and NAT64 addresses are unwrapped
first). It runs when a channel is saved (`build_notifier`, so an unacceptable destination is a
`BadRequest` before anything is persisted) and again immediately before every send
(`HttpSender::post_json`), which is what limits DNS rebinding. The client caps redirects at zero,
sets 5 s connect / 15 s total timeouts, and never reads the remote body - `RemoteRejected` reports
the status only, removing the oracle. SMTP channels are validated by host/port through the same
guard. Tests: table-driven `url_guard` cases per rejected range, plus
`alerts::service::tests::channels_pointing_at_internal_destinations_are_refused_on_save`.
Residual: the connection is not pinned to the checked address, and item 5-2 has a parallel
validator for service checks - consolidating both into a shared crate is a follow-up.

**Consolidation (2026-09-15).** Both residuals above are closed. The two independently written
validators are now one shared module, `crates/uplink-core/src/net_guard/`
(`NetGuard`, `GuardPolicy`, `AddressClass`/`classify`, `SafeUrl`, `CheckedDestination`,
`HostResolver`), used by the agent's alert channels
(`crates/uplink-agent/src/alerts/notify/{mod,sender,smtp}.rs`) and by the collectors' service
checks (`crates/uplink-collectors/src/reachability/checks/**`). Both duplicates -
`crates/uplink-agent/src/alerts/url_guard.rs` and `crates/uplink-core/src/checks/guard.rs` - are
deleted, and no wrapper remains that could skip a check. The merged guard keeps the strictest
behaviour of each side: full range classification with IPv4-mapped, NAT64 and IPv4-compatible
unwrapping; validation when a destination is saved *and* again immediately before every send
(SMTP included); re-validation of every address after DNS resolution and on every redirect hop;
and, for every HTTP(S), TCP and TLS destination, the connection pinned to the address that was
validated, so a re-resolve cannot swap it. SMTP is the documented exception: `lettre` resolves the
relay host itself and offers no address override, so an SMTP channel is re-validated immediately
before every send (`SmtpNotifier::notify`) but not pinned - a residual rebinding window that would
take a different mail transport to close.
Per-caller differences are `GuardPolicy` values rather than weaker code paths - alert channels
use `GuardPolicy::strict` (`https` only, redirect cap 0, 5 s connect / 15 s total; a guard with a
non-zero cap is refused at `HttpSender` construction) and service checks
`GuardPolicy::service_check` (redirect cap 3, the target's own validated timeout) plus their
per-target LAN and plaintext opt-ins. Unspecified, multicast, broadcast, documentation,
benchmarking and reserved space is refused for every caller, opted in or not. Merged test suite:
`crates/uplink-core/tests/net_guard.rs`.

**Who can reach this path (2026-09-28, item 20-13).** `UpsertChannel` (remote kinds),
`SetChannelSecret` and `TestChannel` no longer require an elevated token on Windows; any interactive
user may run them (see F4). The guard above is therefore the bound on where a standard user can make
the agent send, and it applies to that caller unchanged:
`alerts::service::tests::an_interactive_user_manages_remote_channels_and_the_ssrf_policy_still_applies`
drives an unelevated interactive caller through `AlertsService::handle` and asserts a loopback
webhook destination is still refused with `BadRequest` and not stored. Write-only secrets (F1, F6)
and at-rest channel encryption are unchanged.

### F3 (high, unelevated on Windows / polkit-gated on Linux) Unbounded probe volume: the agent as a flood tool

`ReachabilityEngine::upsert_target` validates only that `id` and `host` are non-empty
(`crates/uplink-collectors/src/reachability/service.rs:224`). There is no cap on the number of
targets, and per-target probe volume is taken almost verbatim from the wire type:
`PingOptions::for_target` uses `target.ping_count.max(1)` with a fixed 200 ms inter-probe interval
(`crates/uplink-collectors/src/reachability/common/prober.rs:28`), and `TraceOptions::for_target`
uses `max_hops` and `timeout_ms` as given (`prober.rs:47`). The scheduler only floors intervals at
1 s and caps *concurrent runs* at 4 (`crates/uplink-collectors/src/reachability/common/scheduler.rs:150`,
`SchedulerConfig::default` at `scheduler.rs:80`), which does not bound a single run: a target with
`ping_count: u32::MAX` produces an effectively unbounded packet stream at a victim address, from a
privileged raw-socket process (`reachability/linux/trippy.rs:80`, `PrivilegeMode::Privileged`).
`RunNow` (`service.rs:564`) lets the caller trigger runs on demand. Targets are also persisted
(`service.rs:217`), so the flood survives restarts.

Recommendation: clamp in the engine (not the UI): `ping_count` <= ~60, `timeout_ms` to a sane
range, minimum `ping_interval_secs` (e.g. 5 s), a maximum target count (e.g. 64), and a global
probe-rate budget. Reject out-of-range values with `BadRequest` rather than silently clamping, so
the UI can surface it. Add regression tests asserting each cap.

Status: **resolved 2026-09-15** (item 4-5, finishing what item 5-2 started). `ProbeLimits`
(`crates/uplink-collectors/src/reachability/common/limits.rs`) bounds every probe-volume field of
*every* target, not only the ones carrying a service check: at most 64 targets, `ping_count`
1..=60, `max_hops` 1..=64, `ping_interval_secs` and `trace_interval_secs` 5..=86400 s, `timeout_ms`
100..=30000 ms. The interval and timeout bounds are `uplink_core::net_guard`'s own constants, so a
plain target and a check target are held to the same numbers
(`limits_agree_with_the_service_check_bounds`). Inter-probe spacing stays a fixed 200 ms
(`PROBE_SPACING`, never caller-controlled), so `max_ping_count` is what bounds a single run's
packet rate, and concurrent runs stay capped by `SchedulerConfig::max_concurrent` - that bound is
not restated in `ProbeLimits`, so the two cannot disagree. An out-of-range value is **refused**
with `BadRequest` naming the field, never clamped (`ReachabilityEngine::upsert_target`), and
`PingOptions::for_target`/`TraceOptions::for_target` re-check at the probe path, so a target that
arrived another way - persisted by an older build, or written straight into the settings store -
cannot send either. What item 5-2 already covered: `ping_interval_secs`, `timeout_ms` and the
condition count, but only when `target.check.is_some()`; target count, `ping_count`, `max_hops`
and `trace_interval_secs` were unbounded for every target. Tests (table-driven, just inside
accepted and just outside refused): `probe_volume_bounds_are_refused_not_clamped`,
`the_number_of_targets_is_capped`, `an_out_of_range_persisted_target_never_reaches_the_prober`
(`crates/uplink-collectors/tests/reachability_service.rs`) and
`probe_options_refuse_out_of_range_targets` (`common/prober.rs`).

This pass also closed F4's reachability follow-up: `ReachabilityBackend::handle` now calls
`ConsentGate::check_reachability` on every `Configure` command before it reaches the engine, with
the class and the platform rule defined once in
`crates/uplink-collectors/src/reachability/consent.rs` and `uplink_agent::authz` re-exporting
`ConsentClass` and delegating `ConsentGate::check` to it.

**Who can reach this path (2026-09-28, item 20-13).** `UpsertTarget` and `RunNow` no longer require
an elevated token on Windows; any interactive user may run them (see F4). `ProbeLimits` is therefore
the bound on what a standard user can make the agent send, and it applies to that caller unchanged:
`probe_limits_still_bound_an_admitted_interactive_caller`
(`crates/uplink-collectors/tests/reachability_service.rs`) drives an unelevated interactive caller
through `ReachabilityBackend::handle` and asserts an out-of-range `ping_count`, an interval below the
floor and the target after the cap are all refused with `BadRequest` and nothing is stored.

### F4 (high, unelevated) Windows `Configure` requires no elevation or consent; Linux requires `auth_admin`

`WindowsAuthorizer::granted_tier` maps any *interactive* token to `Configure`
(`crates/uplink-agent/src/authz.rs:58`), and the pipe DACL admits `INTERACTIVE`
(`crates/uplink-proto/src/transport/policy.rs:27`, `:47`). On Linux the same tier requires the
polkit action `dev.arcaneuplink.configure`, whose default is `auth_admin`
(`crates/uplink-agent/dist/linux/dev.arcaneuplink.policy`), evaluated per request at the point of
the call (`crates/uplink-agent/src/authz.rs:181`).

So on Windows any standard user (or any code running in their session) can reconfigure the
LocalSystem agent with no prompt: write channel secrets, trigger outbound requests (F2), create
probe targets (F3), change alert rules and quiet hours, force an installs rescan, and change the
agent's log level (`crates/uplink-agent/src/agent_pillar.rs:102`). Combined with F1 they can also
read back previously configured webhook secrets. This is a deliberate tier mapping from item 1-1,
but the two platforms enforce materially different trust levels for identical operations.

Recommendation: decide the intended Windows policy explicitly. Either require an elevated admin
token for `Configure` (matching `auth_admin`), or keep `Configure` for interactive users but gate
the egress-capable subset (`SetChannelSecret`, `TestChannel`, `UpsertChannel`, reachability
`UpsertTarget`/`RunNow`) behind an elevation/consent check. Document whichever is chosen in the
threat model, because the current asymmetry is easy to mistake for parity.

Status: **decided 2026-09-28** (item 20-13, superseding the 2026-09-15 resolution from item 4-5).
The history matters for reading the code, so it is kept below the current model.

**Current model: three consent classes.** `Configure` still admits an interactive token on Windows
(`WindowsAuthorizer::granted_tier`). Every `Configure` command then passes `ConsentGate::check`,
which reads the command's `ConsentClass`:

| Class | Windows callers admitted | Commands |
|---|---|---|
| `LocalSetting` | any caller the tier check admitted | rules, quiet hours, acknowledge/snooze, delete channel/target, toast `UpsertChannel`/`TestChannel`, log level, updates `CheckNow`/`Install`/`SetSettings` (enabling auto-update included since 2026-12-03), agent `SetGeoipDownload`/`RefreshGeoip` (since 2026-12-03), agent `ReportConnectionLoss` (clamped, rate limited and deduplicated in `crates/uplink-agent/src/connection_loss.rs`) |
| `Egress` | an interactive token, an elevated administrator or SYSTEM; refused for a non-interactive token (service, network or batch logon) and for an unidentified caller | reachability `UpsertTarget`, `RunNow`; alerts `UpsertChannel` (remote kinds), `SetChannelSecret`, `TestChannel` (remote kinds, and an id with no stored channel) |
| `Privileged` | an elevated administrator or SYSTEM only | `SetLocalApi`, `RotateLocalApiToken`, `SetStorage`, events `SetWatchPaths`; **the default for any unclassified command** |

The class and the platform rule are defined once, in
`crates/uplink-collectors/src/reachability/consent.rs` (`ConsentClass::windows_decision`), with
`crates/uplink-agent/src/authz.rs` re-exporting `ConsentClass` and delegating to it, so the
pillars cannot drift (`authz::tests::reachability_classification_has_one_source`). The
classification is declarative: `ConsentPolicy::TABLE` in `authz.rs` and `LOCAL_SETTINGS`/`EGRESS`
in `consent.rs`, with `ConsentClassified::command_name` an exhaustive match (a new variant is a
compile error) and an unlisted name falling to `Privileged`, so a new command fails closed at the
strictest class. `UpsertChannel` and `TestChannel` are refined by channel kind
(`ConsentPolicy::channel_class`). The `Privileged` rows are pinned by
`authz::tests::privileged_rows_are_exactly_the_standing_machine_wide_changes`.
Enforced at every `Configure` boundary: `AlertsService::handle`, `AgentPillarService::handle`,
`UpdatesService::handle` and `ReachabilityBackend::handle`. A caller with no peer credentials
(`peer: None`, an in-process backend) is refused for everything but `LocalSetting`.

**Linux (2026-12-02).** The same classes pick the polkit action, per request, in the dispatcher
(`Dispatcher::authorize` -> `ConsentPolicy::request_class` -> `Authorizer::authorize_command`;
`LinuxAuthorizer` maps the class with `polkit_action_for_class` in
`crates/uplink-agent/src/authz.rs`):

| Class | polkit action | Default (`dev.arcaneuplink.policy`) |
|---|---|---|
| `LocalSetting`, `Egress` | `dev.arcaneuplink.configure-egress` | `allow_active=yes`, `allow_inactive=no`, `allow_any=no` |
| `Privileged`, and any command the dispatcher cannot classify | `dev.arcaneuplink.configure` | `allow_active=auth_admin` (unchanged) |

The class is the same `ConsentClassified::consent_class` the pillars enforce, so it is never weaker
than their own gate. It fails closed to `Privileged` for a `Configure` command of a pillar with no
`ConsentPolicy::TABLE` rows (installs, network and resources settings, installs `Rescan`). Events
`SetSettings` is `LocalSetting` here because the events pillar refuses one that changes what only
the `Privileged` `SetWatchPaths` may change (see Events settings), so on Linux only the system-file
watch and silencing System file changed need `auth_admin`.
`ConsentGate::check` keeps allowing a Unix peer, because the dispatcher's polkit check already
covered the class. The defaults are used deliberately rather than a `.rules` grant, because polkit
0.105 (Ubuntu 22.04) ignores `.rules` files; `50-arcane-uplink.rules` grants nothing on the
agent's actions. Tests: `authz::tests::polkit_action_follows_the_consent_class_only_for_configure`,
`linux_member_runs_local_and_egress_commands_but_privileged_needs_auth_admin`,
`linux_egress_action_still_needs_admission_and_an_identifiable_process`,
`windows_tier_check_ignores_the_class`, `request_class_matches_the_pillars_own_classification`,
`dispatch::tests::configure_commands_carry_their_consent_class_to_the_authorizer`, and
`packaging/linux/tests/polkit-rules.test.mjs` (policy defaults and action ids match the agent).

**User decision (2026-09-28, item 20-13, "narrow" scope).** The user asked that adding a
reachability target, running it now, adding a remote alert channel, setting its secret and
test-sending it work for any interactive user with no elevation and no elevation messaging: the
agent runs as SYSTEM and acts on behalf of the signed-in user. Of the two scopes offered, the user
chose the narrow one - only those commands moved (`Egress` became interactive-admitted), while the
standing machine-wide changes that had shared the same class (the local REST API listener and its
token, enabling unattended installs) moved to the new `Privileged` class and keep the elevated
token they required before (enabling unattended installs later became a `LocalSetting` - see
"Decision: enabling auto-update is a local setting" under In-app updates). Tests:
`authz::tests::windows_egress_is_admitted_for_any_interactive_user`,
`windows_privileged_changes_keep_elevation`, `every_configure_command_is_classified`,
`reachability::consent::tests::*`, `an_interactive_user_may_probe_but_a_non_interactive_token_may_not`
(`crates/uplink-collectors/tests/reachability_service.rs`),
`alerts::service::tests::sending_commands_need_an_interactive_caller_and_settings_changes_do_not`,
`an_interactive_user_manages_remote_channels_and_the_ssrf_policy_still_applies`,
`test_channel_is_classified_by_the_stored_channel_kind`, and the unchanged
`tests/local_api_wiring.rs` refusals for an unelevated caller.

**Residual risk, accepted by that decision.** Any interactive local user - including a second
signed-in standard user on a shared or multi-user host, and any code running in such a user's
session - can make the SYSTEM agent probe, or send an alert notification to, a host of their
choosing, with no prompt. This is the asymmetry F4 originally reported, re-opened on purpose for
the egress subset. Since 2026-12-02 (user decision D2, option A) Linux matches it: any member of
the `arcane-uplink` socket group, from an active local session, can run the `LocalSetting` and
`Egress` commands with no prompt - including updates `Install` of the pinned, verified release,
which starts the root update helper. Linux bounds the caller set more tightly than Windows: only
root, the agent user and socket-group members are admitted at all, and an inactive or remote
(SSH) session is refused rather than prompted. What bounds it is not
consent but the pillars' own guards, all unchanged and all applied to an unelevated caller:
`ProbeLimits` (at most 64 targets, bounded ping count, hop count, intervals and timeouts, refused
never clamped - F3), the `net_guard` SSRF policy on every channel destination, checked on save and
before every send (F2), write-only channel secrets and fields (F1, F6) and at-rest channel
encryption. A user can also see and remove another user's targets and channels, as any
`Configure` caller always could. Not verified live: the checks were run as unit and integration
tests against synthetic peer credentials; a run against the installed service and
`cargo xtask agent --privileged` confirming no prompt or elevation message appears is pending.

**History.** On 2026-09-15 (item 4-5) the user chose the second option above: `Configure` kept
admitting an interactive token, but the whole egress-capable subset - including `SetLocalApi` and
`RotateLocalApiToken` - required an elevated administrator (or SYSTEM) token, and anything
unclassified defaulted to `Egress`. On 2026-09-26 (item 19-8) that elevation became obtainable in the
moment through a short-lived elevated helper (see "In-the-moment elevation consent"), for
reachability `UpsertTarget` only. On 2026-09-28 (item 20-12) `TestChannel` was refined by the stored
channel's kind, because it carries only a channel id: `AlertsService::handle` looks up the *stored*
channel before the consent check and reuses `ConsentPolicy::channel_class`, so a desktop-toast
test-send is a `LocalSetting`; an id with no stored channel is never passed to `channel_class` and
stays `Egress` (fail closed). That refinement is kept. Item 20-13 then made the 19-8 helper's only
row unnecessary; the helper's allow-list is now empty and it performs nothing.

### F5 (high, unelevated) Service check URLs are returned in full to any `Read`-tier caller

Found 2026-09-15 (item 5-4), tracked as item 4-6. `ReadCommand::Targets` and `ReadCommand::Target`
returned each `TargetStatus` with the stored `Target` cloned verbatim
(`crates/uplink-collectors/src/reachability/service.rs:287`, `:595` at `0a5168b`), so
`ServiceCheck.kind` `CheckKind::Http { url }` (`crates/uplink-proto/src/reachability.rs:217`) left
the agent exactly as saved - query-string tokens included - to every admitted IPC client and to
the local REST API's `/v1/reachability` resource, which issues the same `Targets` command
(`crates/uplink-agent/src/runtime/read_source.rs`). The egress guard already refuses
`user:password@` on save, but a URL persisted by an older build or written straight into the
settings store was returned with its credentials too. Same class as F1: a secret readable back
through a `Read`-tier response. The incident report model already excluded `ServiceCheck` for this
reason (`crates/uplink-agent/src/runtime/reports.rs`); the read commands did not.

Status: **resolved 2026-09-16** (item 4-6). Decision: the check URL is treated like a channel
secret, because the edit form does not need the full URL to be usable - it needs to identify the
target and to not lose the URL on re-save. Read-tier responses carry `SafeUrl::redacted` (scheme,
host, port, path) plus a new additive `ServiceCheck::url_set` flag
(`crates/uplink-proto/src/reachability.rs:264`, `#[serde(default)]`, legacy round-trip test
`service_checks_written_before_url_set_still_deserialise`). The `WriteOnlyUrl` trait
(`crates/uplink-collectors/src/reachability/checks/url_contract.rs`) holds both directions:

- `redact_for_read` runs where every `TargetStatus` is built (`ReachabilityEngine::status_of`,
  `service.rs:298`), so IPC, the local REST API and any in-process reader get the same redacted
  form. It mints the `SafeUrl` through the check's own guard policy
  (`CheckPlan::destination_policy`); a stored URL the guard refuses - embedded credentials -
  fails closed to an empty string rather than being rendered another way. Execution and the
  condition DSL still read the unredacted target (`ReachabilityEngine::target`, `CheckPlan::compile`).
- `keep_stored_url` runs first in `upsert_target` (`service.rs:242`): `url_set: true` restores the
  stored URL byte for byte and ignores the `url` sent, `false` replaces it, and keeping a URL that
  is not stored is `BadRequest`. The flag never persists. Clearing is explicit - changing the
  check kind or removing the check.

The UI form (`ui/src/features/reachability/lib/checkForm.ts`, `components/CheckFields.tsx`) shows
the redacted form with "Replace URL", mirroring the channel secret form, and never echoes the
display form back. Regression tests: `crates/uplink-agent/tests/read_tier_url_redaction.rs`
(IPC `Targets`/`Target` and the live local REST API body carry no userinfo or query; edit-and-resave
preserves the persisted URL exactly; replace and explicit clear), the `url_contract` unit tests,
and the `checkForm`/`CheckFields` Vitest cases. Each was revert-checked.

Residual: the path is kept by design, so a secret embedded in a URL *path* (for example
`/hooks/<token>`) is still visible at `Read` tier. Neighbour audit, not changed here:
`Target.host` and a check's `conditions` are returned verbatim as the target's identity and its
user-authored rules, and `host` is not refused when it is URL-shaped; the `alerts` pillar's
`ChannelView` returns ntfy `server_url`/`topic`, Gotify `server_url` and SMTP `username` verbatim
(`crates/uplink-proto/src/alerts.rs:234`), where a public ntfy topic acts as a bearer capability and
a server URL may carry a query token - that pillar is not on the local REST API. Tracked and
resolved as F6.

### F6 (high, unelevated) Alert channel fields that grant access are returned to any `Read`-tier caller

Found 2026-09-16 by the F5 neighbour audit, tracked as item 4-11. `ReadCommand::Channels` built each
`ChannelView` from the stored `ChannelConfig` cloned verbatim (`crates/uplink-agent/src/alerts/service.rs:199`
at `0a5168b`), so every admitted IPC client received the ntfy `topic`, the full ntfy and Gotify
`server_url` and the SMTP `username`. On a public ntfy server the topic name is the only access
control: anyone who learns it can subscribe to or publish on the channel. A server URL can carry a
reverse-proxy capability in its path or credentials in its userinfo, and an SMTP username is half of
the credential pair (an API key id on several providers). Same class as F1 and F5. The keyring
secrets themselves (webhook/Discord/Slack URL, ntfy/Gotify token, SMTP password) were already
write-only. The `alerts` pillar is not a local REST API resource
(`crates/uplink-agent/src/runtime/read_source.rs`), so exposure was IPC `Read` tier only.

Status: **resolved 2026-09-16** (item 4-11). Classification, conservative where a field could grant
access:

| Kind | Field | `Read` tier | Reason |
|---|---|---|---|
| Webhook, Discord, Slack | URL | `secret_set` only (unchanged) | the URL is the credential |
| ntfy | `topic` | withheld, `topic_set` | bearer capability on public servers |
| ntfy, Gotify | `server_url` | origin only (scheme, host, port), `server_url_set` | path may be a capability, userinfo a credential, query a token |
| ntfy, Gotify | token | `secret_set` only (unchanged) | credential |
| SMTP | `username` | withheld, `username_set` | half of the credential pair |
| SMTP | password | `secret_set` only (unchanged) | credential |
| SMTP | `host`, `port`, `tls`, `from`, `to` | shown | locate the relay and recipients, grant no access |
| Desktop toast | - | - | no configuration |

The fields stay in the settings store rather than moving to the keyring, which holds one secret per
channel; they are redacted at `Read` tier with additive `#[serde(default)]` `*_set` flags on
`ChannelKind` (`crates/uplink-proto/src/alerts.rs:240`, legacy round-trip test
`channel_kinds_written_before_the_set_flags_still_deserialise`). The `WriteOnlyChannelFields` trait
(`crates/uplink-agent/src/alerts/channel_contract.rs`) holds both directions, mirroring F5's
`WriteOnlyUrl`:

- `redact_for_read` runs where every `ChannelView` is built (`AlertsHub::channel_views`,
  `service.rs:211`). The server URL origin is rendered from a `SafeUrl` minted by the notifier
  sender's own guard, so a stored URL the guard refuses - embedded credentials - fails closed to an
  empty string. Notifiers are still built from the unredacted `channel_configs`.
- `keep_stored_fields` runs first in `UpsertChannel` (`service.rs:342`): a set flag restores the
  stored value byte for byte and ignores the one sent, a cleared flag replaces it, and keeping a
  value the channel does not have (other kind, none or empty) is `BadRequest`. The flags never
  persist. Clearing is explicit - replacing with an empty value, or for the username, no value.

The UI form (`ui/src/features/alerts/components/{ChannelForm,WriteOnlyField}.tsx`,
`lib/channelKinds.ts`) shows the origin or "set" with a Replace action, mirroring the channel
secret, starts from `channelForEdit` so the redacted text is never an input value and never sent
back. Regression tests: `crates/uplink-agent/tests/alert_channel_redaction.rs` (the wired agent's
IPC `Channels` response as a `Read`-tier caller carries no topic, path, userinfo, query or username;
`/v1/alerts` is `404` and no local REST API resource carries them), `alerts::service::tests`
(`ntfy_topic_and_server_path_survive_a_resave_and_still_receive_notifications` and
`gotify_server_path_and_smtp_username_are_withheld_and_kept`: edit-and-resave keeps the persisted
values exactly, replace and clear work, and `TestChannel` delivers to the real topic and server path
through a mock), the `channel_contract` unit tests and the `ChannelForm` Vitest cases. Each was
revert-checked. The local REST API assertion guards against a future exposure of `alerts`; it cannot
fail today because that pillar is not routed.

Rest of the alerts `Read` surface, audited clean: `Rules` (`RuleKind` carries series names, target
and app identity ids, event kinds), `Alerts`/`Topic::Lifecycle` (`AlertContext` summaries and
details come from rule names, target ids, hop addresses, app display names and package names;
`acknowledged_by` is the acting SID or uid), `ActionsLog` (channel id plus the URL-free F1 failure
reason; acknowledge/snooze audit rows with the actor are excluded) and `Topic::Toasts` (rule name and
summary). Residual, not changed: Gotify skips the save-time destination check while no token is set
(`build_notifier` requires the token before `check_url`, `crates/uplink-agent/src/alerts/notify/mod.rs:225`),
so an unacceptable Gotify URL can be stored - it is still refused on send and when the token is set,
and its `Read` form fails closed. The withheld values remain readable to anyone who can read the
settings table directly (M1). Both residuals are now closed: the Gotify save-time check by item 4-14,
and the settings-table exposure by item 4-15, which encrypts these fields at rest (see M1).

### M1 (medium, unelevated) Monitoring database and logs are readable by every local user

`SECURE_DIRECTORY_SDDL` grants Built-in Users `0x1200a9` (read + execute), inherited by children
(`crates/uplink-agent/src/secure_dir.rs:32`), and the installer applies the same DACL to
`%ProgramData%\ArcaneUplink` (`packaging/windows/scripts/common.ps1:29`,
`packaging/windows/scripts/postinstall.ps1:35`). The SQLite store lives in that directory
(`crates/uplink-store/src/config.rs:87`), so any local user can read the full monitoring history:
process names and image paths, per-app remote endpoints, installed packages, alert history and the
actions log (which may contain the secrets from F1). On Linux the state directory is `0750` with
`UMask=0007` (`crates/uplink-agent/dist/linux/arcane-uplink-agent.service`), so every member of
group `arcane-uplink` - i.e. every UI user - can read the DB file directly, bypassing IPC tiering.

The write side is correctly locked down (SYSTEM/Administrators only; reparse points and untrusted
owners are quarantined, `secure_dir.rs:67`), so this is disclosure, not escalation.

Recommendation: drop the `BU` ACE from the data root (keep it only for a logs subdirectory if
user-readable logs are wanted) and use `0700`/`UMask=0077` for `/var/lib/arcane-uplink`, so that
reads go through the IPC tier check instead of the filesystem.

Status: **partially resolved 2026-09-15** (item 4-5). `SECURE_DIRECTORY_SDDL` is now
`D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)` - SYSTEM and Administrators only, no `BU` ACE
(`crates/uplink-agent/src/secure_dir.rs`), asserted by
`secure_dir::tests::creates_protected_directory_and_quarantines_untrusted_owner`. On Unix,
`StoreConfig::ensure_data_directory` creates the data root `0700` and tightens an existing looser
directory, called from `StoreConfig::resolve` (`crates/uplink-store/src/config.rs`).
**Still open**, both outside item 4-5's ownership: the Windows installer re-applies the old DACL
including `(A;OICI;0x1200a9;;;BU)` (`packaging/windows/scripts/common.ps1:28`), and the packaged
unit still sets `UMask=0007` with `StateDirectoryMode=0750`/`LogsDirectoryMode=0750`
(`crates/uplink-agent/dist/linux/arcane-uplink-agent.service:29`), which must become `0077`/`0700`
for the mode fix to survive a package install.

**Alert channel fields encrypted at rest (2026-09-17, item 4-15).** The fields F6 withholds at
`Read` tier - ntfy topic, ntfy and Gotify server URL, SMTP username - are no longer stored in
plaintext in the `settings` table (`alerts.channels`).
`ChannelFieldCipher` (`crates/uplink-agent/src/alerts/channel_cipher.rs`) encrypts them at the
settings-store boundary only (`AlertsHub::save_channels` and `AlertsHub::load_with_sender` in
`alerts/service.rs`); notifiers and the F6 `Read`-tier contract are unchanged.

- Cipher: XChaCha20-Poly1305 (RustCrypto `chacha20poly1305` 0.11.0, `Apache-2.0 OR MIT`) with a
  random 192-bit nonce per write. The associated data is a domain tag, the length-prefixed channel
  id and the field name, so ciphertext moved to another channel or field fails authentication.
- Envelope: `enc:v1:<base64(nonce || ciphertext || tag)>` in place of each value, so the stored
  `ChannelConfig` keeps its shape. A non-empty value without the prefix was written by an older
  build; it is opened once and the whole list is re-encrypted on the same load. A legacy value
  that happens to begin with `enc:v1:` fails closed.
- Data key: 256 random bits, generated on first use and stored in `SecretStore` under the reserved
  entry `arcane-uplink.channel-fields.key` - Windows Credential Manager and macOS Keychain through
  `KeyringSecretStore`, and on Linux the `0600` `alerts-secrets.json` file under
  `/var/lib/arcane-uplink`. It is never logged or sent over IPC, and the cipher zeroises it on drop.
  `UpsertChannel`, `DeleteChannel` and `SetChannelSecret` refuse the reserved id, so no IPC caller
  can overwrite or delete the key.
- Fail closed: a missing, corrupt or unreadable key, a malformed envelope or an authentication
  failure makes the affected channel unusable. No notifier is built, `TestChannel` returns the
  reason, and the `alerts.fan_in` collector reports `Degraded` with the channel id and reason. The
  `Read` form of such a channel still withholds its fields. Plaintext is never substituted. The
  stored ciphertext is kept verbatim on every later save, and no new key is generated while any
  unreadable ciphertext exists: saving a channel that needs a key fails instead. Recovery is to
  delete or fully replace the broken channels.
- Linux limit: the key file shares the database's trust boundary (same directory, same service
  account). This protects a copied database or backup, not a compromised service account or root.
  A Windows service and an interactive console agent use different keyring scopes, so ciphertext
  written by one reads as "key missing" in the other and fails closed. Follow-up to evaluate only:
  binding the Linux key to `systemd-creds` (host key or TPM2) instead of a plain file.
- Tests: `alerts::channel_cipher::tests` (the sealed form holds no plaintext and opens back exactly
  with a fresh nonce per write, a swap between channels or fields fails, legacy plaintext opens and
  asks for a reseal, a missing key fails closed and is not regenerated over ciphertext, a wrong or
  corrupt key fails closed and is never replaced).
  `alerts::service::tests::a_lost_field_key_leaves_encrypted_channels_unusable_and_degraded`, and
  the 4-11 hub tests now assert that the raw stored bytes carry no sensitive value and deliver after
  a reload from ciphertext. `crates/uplink-agent/tests/alert_channel_encryption.rs` runs the wired
  agent over a legacy plaintext channel list and asserts on the raw SQLite `settings` row. Each
  test was revert-checked.

**Linux verification (2026-09-15).** `#[cfg(unix)]` test
`config::tests::the_data_directory_is_created_owner_only_and_a_loose_one_is_tightened`
(`crates/uplink-store/src/config.rs`) run on Linux (`rust:1.97.1` container, bind-mounted repo,
container-local target volume): passes; a one-off in-container check independently confirmed the
created store root is mode `0700`. Revert-check (temporarily changing `OWNER_ONLY` to `0o750`):
the test failed as expected (`left: 488, right: 448`), the file was restored byte-identically
(`sha256sum` match against the pre-change baseline, `git diff` empty), and the test passed again.

### M2 (medium, admin) eBPF object path can be overridden at runtime by the service environment

`locate()` reads `UPLINK_EBPF_OBJECT` at *runtime* and loads whatever file it points at, before
falling back to the build-time embedded bytes and then `/usr/lib/arcane-uplink/uplink-ebpf.bpf.o`
(`crates/uplink-collectors/src/network/linux/ebpf/object.rs:64`, embed at `:21`). The bytes are
handed straight to `EbpfLoader::load`
(`crates/uplink-collectors/src/network/linux/ebpf/mod.rs:231`). Item 4-3's invariant is that the
agent only ever loads code embedded at build time, never a runtime-suppliable path. Exploitation
requires control of the agent's environment (root, the unit file, or a packaging bug), and the
agent holds `CAP_BPF`/`CAP_PERFMON`, so a planted object runs with kernel-level tracing reach.

Recommendation: gate the env override behind `#[cfg(debug_assertions)]` (or a dev-only feature),
and keep the installed-path fallback only if that path is root-owned and non-writable by the
service account. Add a static check that release builds expose no runtime object-path input.

### M3 (medium, latent) DB-IP GeoIP download has no integrity verification

`Updater::update_dbip` downloads over HTTPS, gunzips and installs with only a size/format sanity
check (`crates/uplink-enrich/src/updater.rs:110`, `MIN_MMDB_SIZE_BYTES` at `:62`), while the
GeoLite2 path verifies a published SHA-256 (`updater.rs:134`). Not currently reachable: nothing in
the agent calls `Updater` (`crates/uplink-agent/src/runtime/enrich.rs:30` only opens existing
files), so this is latent until a scheduled updater lands.

Recommendation: verify a published checksum for the DB-IP file too, or treat the mmdb parser as
the trust boundary and document that explicitly. Do not wire an updater into the privileged agent
without verification.

Status (2026-12-04): no longer latent. `GeoIpProvisioner`
(`crates/uplink-agent/src/runtime/geoip_provisioner.rs`) installs the DB-IP Lite releases at
startup, when a database is over 35 days old, and on the `agent` `RefreshGeoip` command. A file is
installed only after it decompresses within `MAX_MMDB_BYTES`, opens as an mmdb and answers a test
lookup; no published checksum is verified, so integrity still rests on HTTPS to the fixed host.
The recommendation above is accepted as a risk (2026-12-04, human decision): "Accept the risk: a
malformed mmdb is rejected and the parser only reads". The mmdb parser is the trust boundary and no
checksum is added. See "GeoIP database downloads".

### M4 (medium, defence in depth) Webview CSP is disabled

`"csp": null` (`ui/src-tauri/tauri.conf.json:26`). The UI renders agent-sourced strings that
originate from untrusted sources - process names and paths, package metadata, rDNS names, AS names,
alert summaries, and error `message`/`reason` strings. No `dangerouslySetInnerHTML` or `innerHTML`
sink exists today (verified by grep across `ui/src`), and React escapes by default, so there is no
XSS today; but with no CSP, a single future raw-HTML or markdown sink turns an attacker-chosen
process name or DNS record into script execution inside the Tauri webview, which holds IPC
capabilities (`ui/src-tauri/capabilities/default.json`).

Status (2026-12-01): closed by removal. The iced app has no webview, no script engine and no
markup sink; agent-sourced strings are drawn as text only.

Recommendation: set a restrictive CSP (`default-src 'self'; script-src 'self'; object-src 'none'`,
plus whatever `blob:`/`worker-src` the MapLibre/deck.gl map needs) before release.

### M5 (medium, unelevated on Linux console mode) Secret store path ignores the data-dir override and is unprotected on Windows

`FileSecretStore::at_default_agent_root` hardcodes `/var/lib/arcane-uplink` /
`%ProgramData%\ArcaneUplink` (`crates/uplink-agent/src/alerts/secrets.rs:106`, `:166`) and is the
default backend on Linux (`secrets.rs:180`), ignoring `--data-dir`/`ARCANE_UPLINK_DATA_DIR`
(`crates/uplink-agent/src/runtime/config.rs:69`). Two consequences: a redirected data directory
still reads and writes secrets in the machine-wide location (surprising for tests and console
mode, and an unprivileged console agent cannot write there at all), and `restrict_permissions` is a
no-op on Windows (`secrets.rs:154`) so a `FileSecretStore` constructed on Windows relies entirely
on an inherited directory ACL that includes `BU` read (see M1).

Recommendation: derive the secrets path from `RuntimeConfig`, and call
`secure_dir::ensure_secure_directory` on its parent when the file backend is used on Windows.

### L1 (low, unelevated) No cap on concurrent IPC connections on Linux

Per-connection limits are sound: 64 subscriptions and 32 in-flight requests
(`crates/uplink-agent/src/session.rs:33`), 8 MiB frames (`crates/uplink-proto/src/codec.rs:15`).
The accept loop spawns one task per connection with no global cap
(`crates/uplink-agent/src/server.rs:33`). Windows is bounded incidentally by
`MAX_PIPE_INSTANCES = 64` (`crates/uplink-proto/src/transport/windows.rs:52`); the Unix listener has
no equivalent, so a group member can open unbounded connections, each with 64 subscriptions.
Recommendation: add a connection cap plus a per-uid/SID cap.

### L2 (low, admin) `--log-dir` is used unchecked on the Linux privileged host

`systemd::run` passes `options.log_dir` straight to the logger
(`crates/uplink-agent/src/systemd.rs:27`), with no Linux equivalent of `secure_dir`'s ownership and
reparse-point checks - unlike the Windows service, which refuses to start on an untrusted log
directory (`crates/uplink-agent/src/service_windows.rs:131`). Only root (via the unit file) can set
it, and the agent is unprivileged with `NoNewPrivileges=yes`, so impact is limited to writing agent
logs into an attacker-chosen path if an administrator is tricked into setting it.
Recommendation: at minimum verify the directory is not a symlink and is owned by root or the
service account, mirroring `RuntimeConfigError::UnsecurableOnLinux`'s reasoning
(`crates/uplink-agent/src/runtime/config.rs:25`).

### L3 (low) Unknown data silently coerced to 0 in untrusted parsing

Per the review brief, places where unknown input becomes `0` rather than an error or `None`:
package-source cursors (`crates/uplink-collectors/src/installs/linux/dnf.rs:170`, `dpkg.rs:341`,
`pacman.rs:233`, `snap.rs:163`, `zypper.rs:178`) fall back to "read from the beginning", which
re-emits history rather than failing; a missing dnf end timestamp becomes epoch 0
(`dnf.rs:388`); DNS record type and TTL from `systemd-resolved` become 0 when absent
(`crates/uplink-collectors/src/network/linux/dns/resolved.rs:72`, `:105`). None is memory-unsafe
and none crosses a privilege boundary, but a malformed package DB or resolver reply can produce
misleading install timelines and 1970-dated events. Note the contrast with the byte-count contract,
which is correctly `None`-not-0 (`crates/uplink-agent/src/runtime/persistence/flows.rs`).
Recommendation: log and skip malformed cursors/timestamps instead of defaulting.

### L4 (low, admin) No explicit DLL search-order hardening

Neither the agent nor the UI calls `SetDefaultDllDirectories`/`SetDllDirectory`, and no
`/DEPENDENTLOADFLAG` linker flag is set (grep across `crates`, `packaging`,
`.cargo/config.toml`: no hits). Mitigations already in place: the service ImagePath is quoted and
escaped by `windows-service` 0.8.1 (`windows-service-0.8.1/src/service.rs:460`), the install
directory is `%ProgramFiles%` under a perMachine NSIS install
(`crates/uplink-app/Cargo.toml` `[package.metadata.packager.nsis]`), and `ProgramData\ArcaneUplink` is not writable by standard
users (`packaging/windows/scripts/postinstall.ps1:35`). So the classic planting paths need
administrator rights already. Recommendation: call
`SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32 | ..._DEFAULT_DIRS)` early in the agent's
`main` and add the check to the 4-1 install test script.

### L5 (low, admin) `ARCANE_UPLINK_DATA_DIR` is honoured in privileged mode

`RuntimeConfig::resolve_with_override` accepts the env var for privileged hosts
(`crates/uplink-agent/src/runtime/config.rs:69`). On Windows the custom directory is secured with
`secure_dir::ensure_secure_directory` first (`config.rs:115`) and only administrators can set the
machine environment of a LocalSystem service; on Linux the privileged path refuses the override
outright (`config.rs:127`, `RuntimeConfigError::UnsecurableOnLinux`). Recorded as an accepted,
correctly-reasoned design point rather than a defect.

## In-app updates (items 12-1 to 12-7, 2026-09-21)

The agent checks a fixed release manifest, downloads the platform installer, verifies it and runs
it with its own privileges (SYSTEM on Windows, a root helper on Linux). This section records the
boundaries that added and the decisions behind them. Code: `crates/uplink-agent/src/updates/`,
wire types `crates/uplink-proto/src/updates.rs`.

### Command surface and tiers

| Command | Tier | Windows consent | Why |
|---|---|---|---|
| `Read(Status)`, `Read(Settings)`, `Topic::Status` | `Read` | - | status and settings carry no secrets |
| `Configure(CheckNow)` | `Configure` | none | fetches the compile-time `MANIFEST_URL` with no caller data, the same request the agent makes every 6 h |
| `Configure(SetSettings)` | `Configure` | none (`ConsentPolicy::TABLE` row `updates/SetSettings`) | local setting, including enabling `auto_update` - see the decision below |
| `Configure(Install { version })` | `Configure` | none (`ConsentPolicy::TABLE` row `updates/Install`) | see the decision below |

There is no `Act` namespace in `updates` or any other pillar, so the "`Act` tier exposes nothing"
result under "Verified clean" still holds and `tests/act_tier_surface.rs` covers `updates` like
every other pillar.

### Decision: `Install` is `Configure`-tier (item 12-7)

Item 12-1 shipped `Install` as the only `Act` command (Windows: SYSTEM or elevated admin), which
refused the normal unelevated UI and so broke the one-click "Update to vX.Y.Z" entry. 12-7 moved
it to `ConfigureCommand::Install` because the caller supplies nothing that decides *what* runs:

- the request is a version string only - no URL, path, package, signature or arguments;
- the hub installs it only if it equals the latest release from the last successful check of the
  fixed manifest URL, and that release is strictly newer than the running agent
  (`UpdatesHub::install`); anything else is `BadRequest` before any download;
- the package must pass sha256 + minisign against the embedded key, with the signed file name
  equal to the expected asset (which embeds the version), before the installer sees it.

So the caller chooses only *when* an already-authentic upgrade happens. Mechanism: `Install` moved
into the `Configure` command enum rather than keeping an `Act` variant whose `tier()` maps to
`Configure`. That keeps the invariant that the tier is derived from the namespace
(`docs/architecture/contracts.md`), and the dispatcher's opt-in for `Act` pillars (12-1's
`PillarService::ACT_ENABLED`) was removed, so every `Act` request is again refused for every
pillar with no per-pillar exception to audit (`crates/uplink-agent/src/dispatch.rs`). The pillar
re-checks the Windows token at the call (`TierGate::check(peer, Configure)` in
`updates/service.rs`), so a non-interactive token is refused even behind a misconfigured
authorizer. Widget windows cannot reach it: the host refuses every non-`Read` command and topic from a widget caller
(`crates/uplink-host/src/widgets/scope.rs::widget_windows_never_get_configure_or_act`) and
`Caller::guard_command` applies the same policy at runtime.

Linux: `Install` is `LocalSetting`, so since 2026-12-02 it needs polkit
`dev.arcaneuplink.configure-egress` (`allow_active=yes`) rather than `auth_admin` - any socket-group
member in an active session can trigger it, as an interactive user can on Windows (see F4).
Since 2026-12-03 the same holds for `SetSettings`, including enabling `auto_update`.

Residual effects an unelevated Windows user can now cause, all accepted:

- restarting the agent and briefly closing the UI in every session (it is relaunched as each
  session's own user) to move to the newer signed release an administrator would install anyway;
- repeated downloads (up to 512 MiB each, one at a time) by retrying a failing install, from the
  fixed release host only.

### Decision: enabling auto-update is a local setting (2026-12-03)

From 2026-09-28 `SetSettings` enabling `auto_update` was `Privileged`: a manual install is
attended and one-off, while auto-update is a standing machine-wide policy, so it was held to one
elevation. In practice that made the "Install updates automatically" toggle demand "Run Arcane
Uplink as administrator" for a setting whose safety never depended on the elevation. On
2026-12-03 the user chose to make it a `LocalSetting` like `Install`: on Windows any interactive
user may enable it, and on Linux it moved from `dev.arcaneuplink.configure` (`auth_admin`) to
`dev.arcaneuplink.configure-egress`. `ConsentPolicy::update_settings_class` was removed; the table
row `updates/SetSettings` decides every payload.

The unattended path adds no new capability: `AutoUpdateScheduler::tick`
(`updates/scheduler.rs`) calls the same `UpdatesHub::install` as a manual install, so it only runs
the latest release from the fixed manifest, strictly newer than the running agent, after sha256 +
minisign verification against the embedded key, and only inside `allowed_hours`.

Residual risk, accepted: on a shared or multi-user host one unelevated interactive user (or, on
Linux, one socket-group member in an active session) can turn on unattended installs for everyone
on the machine and choose the window in which the agent restarts. The worst case is the same
restart and download effects listed above for a manual install, at a time nobody is present; what
gets installed is still fixed by the manifest, the newer-version rule and the signature. Turning
auto-update off stays unprompted too, so another user can reverse it. Tests:
`authz::tests::enabling_auto_update_is_a_local_setting_on_windows`,
`every_configure_command_is_classified`, `request_class_matches_the_pillars_own_classification`,
and `privileged_rows_are_exactly_the_standing_machine_wide_changes` (no other `Privileged` row
changed).

### B9: fixed-host egress

`MANIFEST_URL` and `RELEASE_BASE_URL` are compile-time constants (`updates/checker.rs`); no IPC
command carries a URL, so there is no caller-steered egress or SSRF. Clients are HTTPS-only with at
most 5 redirects; redirect targets are chosen by the release server (GitLab release links may
redirect to its object storage), not by a caller, and are not trusted for integrity. Size caps:
manifest 64 KiB, package 512 MiB; timeouts 10 s (manifest), 10 s connect / 60 s read (package).
The manifest itself is not signed: a hostile server or network path can withhold updates (freeze)
or advertise a version, but cannot get anything installed without a valid signature, and cannot
downgrade (strictly newer only, and the signed file name embeds the version).

### B10: signature trust root

`packaging/updater/updater.pub` is embedded at compile time (`include_str!` in `updates/verify.rs`);
there is no runtime key override in production. `verify_file` hashes and verifies in one pass
(prehashed minisign only), rejects a different key id, and requires the trusted comment's `file:`
to equal the expected asset name. `VerifiedPackage` can only be built after verification. Rotating
the key needs a release signed with the old key that embeds the new one; a leaked private key is
game over for this boundary until such a release ships (release signing is items 11-6/11-7).

CI key custody: `TAURI_SIGNING_PRIVATE_KEY`/`_PASSWORD` are Protected and scoped to the
`release-signing` environment, which only the release child pipeline's `release:sign` job declares
(`action: prepare`). Build and check jobs, which run repo code (`build.rs`, npm lifecycle scripts)
on runners MR jobs share, produce unsigned installers and never receive the key; `release:sign`
runs in a digest-pinned image on a fresh `general` container, signs with the prebuilt `xtask` binary
without installing repo dependencies, and verifies every `.sig` against `updater.pub`
(`scripts/ci/release-sign.sh`). `scripts/ci/check-gitlab-ci.py` fails if any other job references
the key or the environment, and `release:version` fails while the key is still visible to it.
Residual: the signer signs whatever the build jobs produced, so a compromised build host can get a
tampered installer signed, though it can no longer take the key. User actions (variable scope,
optional runner separation): `packaging/updater/README.md` "One-time GitLab setup".

### B11: Windows SYSTEM-launched NSIS installer and session relaunch

- Only the LocalSystem service installs; a console agent is notify-only.
- Staging: `%ProgramData%\ArcaneUplink\updates`, secured with
  `secure_dir::ensure_secure_directory_chain` (SYSTEM/Administrators only, reparse points never
  followed). Old packages are purged on service start.
- TOCTOU: the package is opened with `FILE_SHARE_READ` only and `FILE_FLAG_OPEN_REPARSE_POINT`,
  re-hashed through that handle, and launched while the handle is held, so it cannot be swapped
  between verification and launch.
- Launch: `<setup>.exe /S /UPDATE`, detached (breakaway from job, own process group); `/R` is not
  passed (it would run a user-context relaunch from session 0). A 15 min timeout kills a hung
  installer; a detached watchdog starts the service again if the installer leaves it stopped.
  `installer.nsi` dialogs carry `/SD` so a silent SYSTEM run can never block on an invisible session-0
  message box.
- Relaunch: `relaunch.json` records `{session_id, user_sid}` only (`deny_unknown_fields`, 16 KiB
  cap, regular file, 1 h max age, deleted on read). `UiRelauncher` starts only
  `<agent exe dir>\uplink-ui.exe`, only into sessions whose current user SID matches the record and
  that do not already run the UI, via `WTSQueryUserToken` + `CreateProcessAsUserW` on
  `winsta0\default` - the process runs as that user, never as SYSTEM.

### B12: Linux root helper and polkit rule

- The agent runs as `arcane-uplink`; it installs only when it is itself owned by the
  `arcane-uplink` deb/rpm (AppImage / tarball are notify-only). It stages the package and a
  `install-request.json` in `/var/lib/arcane-uplink/updates` (0700) and starts
  `arcane-uplink-update.service`.
- `dist/linux/50-arcane-uplink.rules` now has a second rule: `org.freedesktop.systemd1.manage-units`
  for `subject.user == "arcane-uplink"`, unit `arcane-uplink-update.service`, verb `start` only. The
  agent account cannot stop, restart or start any other unit (behaviour test
  `packaging/linux/tests/polkit-rules.test.mjs`). The earlier statement under "Verified clean" that
  the rule grants only `org.freedesktop.policykit.check` is superseded by this.
- The root helper (`uplink-agent update-helper`) trusts nothing the agent wrote: it validates the
  request (`deny_unknown_fields`, canonical semver, deb/rpm key, exact asset file name), opens the
  staging dir and files with `O_NOFOLLOW` and decides on `fstat` of the opened fd (owner, mode,
  link count, regular file, size), copies into its own root-owned `CacheDirectory`, re-verifies
  sha256 + minisign on that copy against the embedded key, requires the version to be strictly
  newer than its own and the format to match what `dpkg -S` / `rpm -qf` report, then runs
  `apt-get` / `dnf` (or `rpm -U`). It always asks systemd to start the agent again afterwards.
  A compromised agent account can therefore make root install at most an authentic, newer signed
  release.
- The helper unit omits `NoNewPrivileges`, `ProtectSystem`, `ProtectHome`, `RestrictSUIDSGID`,
  `MemoryDenyWriteExecute` and `SystemCallFilter`, because a package transaction runs arbitrary
  maintainer scripts and SELinux transitions; the reasoning is in
  `dist/linux/arcane-uplink-update.service`. The agent unit's hardening is unchanged.
- Ubuntu 22.04 (polkit 0.105) ignores `.rules` files: `StartUnit` is refused and the install
  fails closed with a message naming the rules file. The pre-existing `policykit.check` rule has
  the same limitation there. No `.pkla` was added because it cannot scope by unit or verb.

### Tests

`crates/uplink-agent/tests/updates_pillar.rs` (Configure caller installs and reaches the hub; Read
caller refused; non-interactive token refused by the pillar; non-latest, not-newer and
URL/path-shaped versions refused; `Act`-labelled install refused for every caller; auto-update
enabled by an unelevated caller), `tests/act_tier_surface.rs` (no `Act` namespace anywhere, `updates` included),
`authz::tests` (classification table, `TierGate`), `crates/uplink-host/src/widgets/scope.rs` tests and
`uplink-host` router tests (widget windows), plus the per-item suites from items 12-1 to 12-7.

## In-the-moment elevation consent (item 19-8, 2026-09-26)

F4's Windows gate made consent *required*. It did not make it *obtainable* without restarting the
whole application elevated, which is what the user reported. This section records the path added so
a user can approve one egress-capable action at the moment they take it, and the reasoning behind
every part of it. Code: `crates/uplink-agent/src/consent/`, `ui/src-tauri/src/elevation/`,
`ui/src/app/ipc/{elevation.ts,useInlineElevation.ts}`.

**Status: the app side was deleted with the Tauri host (2026-12-01).** Nothing launches the helper
any more; the agent half remains inert and is planned for removal. The `ui/src-tauri` and
`ui/src/app` pointers in this section describe the code as it was reviewed.

**Status: inert since 2026-09-28 (item 20-13).** The helper's only use was reachability
`UpsertTarget`, which item 20-13 moved to the `Egress` class that any interactive user may run
without elevation (see F4). So `consent::request::ALLOWED_COMMANDS` and the app's
`HOST_ALLOWED_COMMANDS` are both **empty**, and the helper's class check (step 5 below) now admits
only `Privileged` commands - none of which its decoder can produce - so it performs nothing even if
a row were re-added. The app refuses every `elevated_pillar_request` without raising a prompt. The
frontend half is gone: `useInlineElevation.ts` is deleted, `elevation.ts` keeps only
`elevationGuidance()` (the relaunch-as-administrator copy still shown for a `Privileged` refusal),
and the reachability form no longer offers "Approve with Windows and save". The helper, the app-side
command and this section's mechanism are kept rather than deleted inside a security-boundary change;
removing them is planned. The rest of this section describes the mechanism as
built and is historical where it names the one-row allow-list.

### What did not change

`ConsentGate` is untouched. No command was reclassified, no "trusted caller" bypass exists, and
nothing is cached or reused: one UAC prompt performs one action and the helper process exits.
`ConsentPolicy::TABLE` and `ConsentClass::of_reachability` are byte-identical to before this item.
Consent became obtainable, not optional.

### Why an elevated child process is the only mechanism

`ConsentGate::check` reads the *connecting client's* impersonated token
(`query_pipe_client`, `crates/uplink-proto/src/transport/windows.rs`). That token belongs to
whichever process opened the pipe, so elevating the agent, or installing it as a SYSTEM service,
cannot satisfy it - both change the agent's token, not the caller's - and an existing connection
cannot be elevated after the fact. The only way to present an elevated token is for an elevated
process to make the call. So the unelevated app asks Windows to start
`uplink-agent elevated-consent` elevated; the UAC prompt is the consent, and the elevated helper
makes one call with its own token.

### B13: unelevated app -> elevated consent helper

| Who is on the low side | Enforced by | State |
|---|---|---|
| the unelevated app, and any other process running as the same user | the helper's own allow-list, the sha256 the approved launch fixed on its command line, a freshness window, an elevation self-check, and a name-shape check on the `--request` argument before any filesystem operation - all inside the elevated process (`consent/request.rs`, `consent/helper.rs`) | added 2026-09-26 |

### The allow-list, and where it is enforced

`consent::request::ALLOWED_COMMANDS` is the entire security surface of the helper. It held exactly
one row - `("reachability", "UpsertTarget")` - the case the user asked for, and is empty since item
20-13. It is enforced in
`ElevatedRequest::approve_with`, **inside the elevated process**, against the command name derived
from the *decoded* payload via `ConsentClassified::command_name`, which is the same function the
consent gate itself uses, so the two cannot name a command differently.

Order of checks, all fail-closed:

1. envelope version must be exactly `REQUEST_VERSION`;
2. the request must be less than 120 s old (and not more than 5 s in the future);
3. the payload must decode into the named pillar's typed `Configure` command - an unknown pillar, a
   `Read` command or an undecodable body is refused. The helper then sends the **typed** value, so
   any field this build does not understand is dropped at decode and never reaches the agent;
4. `(pillar, command)` must be on the allow-list;
5. the command's `ConsentClass` must be `Privileged` (it was `Egress` until item 20-13, when
   `Egress` stopped needing elevation). A command the gate would have allowed unelevated is refused
   even if it were allow-listed: a UAC prompt is only ever the price of an action that needs one.

`ui/src-tauri/src/elevation/mod.rs::HOST_ALLOWED_COMMANDS` mirrors the list in the unelevated app,
but only so a command that could never succeed does not cost the user a prompt first. It is
explicitly **not** a security boundary and the helper trusts nothing it decided.

### The request-passing mechanism and why it is not tamperable

The app writes the request as JSON into a single-use, randomly named file in its own per-user temp
directory (`create_new`, so a pre-created path is never written through; the name comes from the OS
CSPRNG) and puts **the sha256 of those exact bytes** on the elevated child's command line. The
kernel copies that command line into the new process when the AppInfo service creates it, after the
user approves; a medium integrity process cannot subsequently open a high integrity one for
`PROCESS_VM_READ` or `PROCESS_VM_WRITE`. So the digest is fixed at the moment of approval and
cannot be changed afterwards.

That is what closes the time-of-check-to-time-of-use hole. A per-user directory alone would not: a
same-user process may write there freely, so it could overwrite the file in the window between the
prompt and the helper's read. It still can - and it gains nothing, because the helper performs the
request only if the bytes still hash to the approved digest. Substitution, truncation and corruption
all land on the same refusal. The file is deleted as soon as it has been read (and again by the app
on every exit path), and the freshness window makes a file left behind by a crash inert.

Confidentiality follows from the same choice. Only the digest travels on a command line, so a
service check URL in the payload - which finding F5 treats as a secret - is never captured by
process-creation telemetry or a command-line audit policy. The payload itself is readable by
processes running as the same user, which is not a boundary Windows defends (such a process can
already read the app's memory), and by administrators, who can already read the agent's settings
store.

Rejected alternatives: passing the payload itself on the command line (equally untamperable, but it
would put an F5-class secret into every process-creation event, and nothing about it is testable);
a file protected only by directory permissions and an unguessable name (defeated by a same-user
process enumerating the directory); an AEAD-sealed file keyed from the command line (strictly
stronger only in confidentiality against a same-user reader, at the cost of duplicating a cipher
across two crates that deliberately do not share a dependency).

### Launching

`ShellExecuteExW` with the `runas` verb, called from the Tauri host
(`ui/src-tauri/src/elevation/launch_windows.rs`), with `SEE_MASK_NOCLOSEPROCESS` so the exit code
can be read, `SEE_MASK_NOASYNC`, `SEE_MASK_FLAG_NO_UI` and `SW_HIDE` (the agent is a console
subsystem binary, so an approved action must not flash a console window). Deliberately **not**
`Start-Process -Verb RunAs` through PowerShell: item 18-2 uses that in `xtask`, but that is
developer tooling, and shipping it would add a scripting host dependency plus a command line a
script has to re-parse. This is the API `Start-Process -Verb RunAs` itself calls.

The helper is resolved as `uplink-agent.exe` next to the running executable, never from `PATH` and
never from anything the frontend supplies.

### Result channel

The helper's exit code is its only result channel, so nothing written after the fact can change the
outcome the user is shown: `0` performed, `10` not actually elevated, `11` request refused, `12`
agent unreachable, `13` agent refused the command, `14` helper failed, `15` unsupported platform,
`16` the request expired before it was approved. `16` is separate from `11` deliberately: the app
waits up to 180 s for the child but an approval is only performable for 120 s
(`MAX_REQUEST_AGE_MS`), so a user who leaves the UAC dialog up for two minutes and then approves
used to be told the helper had refused them on security grounds. The freshness window is the
security-relevant knob and was left at 120 s; the honest answer for a slow human is "try again", and
the UI keeps the affordance on screen for it (`ElevationOutcome::Expired`). A
cancelled or denied prompt never creates the process at all - the app sees `ERROR_CANCELLED` from
`ShellExecuteExW` and reports it as cancelled, leaving the form untouched. Only `0` is reported as
success.

### Audit

The helper appends one line per attempt - refusals included - to
`<agent log dir>\uplink-elevated-consent.log`, which on Windows is under `%ProgramData%\ArcaneUplink`
and is SYSTEM/Administrators-only (`SECURE_DIRECTORY_SDDL`, finding M1).

That ownership is **checked before every write, not assumed from the directory existing** (fixed
2026-09-26; as first shipped the only test was `is_dir()`). `%ProgramData%` grants `Users`
create-folder with `CREATOR OWNER` inherit, so on a machine where the agent has never installed, a
standard user can pre-create `ArcaneUplink\logs` - or plant a directory junction, which needs no
privilege at all - and steer the elevated `create(true).append(true)` anywhere the administrator
token can write, with partly-controlled content. `ensure_directory` now calls
`secure_dir::is_trusted_directory`, which rejects a reparse point outright (`GetNamedSecurityInfoW`
follows a junction, so an owner check alone would report the *target's* owner) and requires SYSTEM
or Administrators ownership otherwise.

The helper never *creates* that directory: `create_dir_all` would leave it unprotected, and routing
through `secure_dir` would quarantine an existing user-owned data directory by renaming it aside,
which writing an audit line has no business causing. A missing directory drops the line, and an
untrusted one now gets the same answer - which costs nothing, because a machine where the agent has
never run has no agent for the helper to reach either. Dropping a line never changes an outcome: the
exit code is decided independently and no audit failure is ever propagated.

Every variable field is emitted as a quoted, escaped `key="value"` pair (logfmt), so a target id
containing a space, an `=` or a quote cannot forge a second field - unquoted, a target id of
`x outcome=performed` put a second `outcome=` into the row ahead of the real one, in the only record
of what an elevated process was asked to do. Values are also stripped of anything that terminates a
line for a reader, which means U+2028 and U+2029 as well as `Cc` controls: `char::is_control` covers
only the latter, while several JavaScript-based log viewers break lines on the former. The detail
names the target id and host only - never a service check URL (F5).

### Platform scope

Windows only. The `elevated-consent` subcommand refuses to run anywhere else, and the UI affordance
is gated on `supportsInlineElevation`, which is `windows` alone. On Linux the `Configure` tier
already costs a polkit `auth_admin` check evaluated per request and `ConsentGate::check` allows a
Unix peer unconditionally for exactly that reason; a second, Windows-shaped prompt there would
re-introduce the asymmetry F4 closed, in the other direction.

### Reach of the new path

An unelevated user could already raise this prompt by other means: `uplink-agent.exe` is on disk and
any local process may ask Windows to elevate it. What this item adds is a *reason* for the user to
approve one. The residual that follows is the general one for any elevated helper: malware in the
user's session can raise the same prompt at a moment of its choosing and hope the user approves it.

The helper therefore has **two** input surfaces, and both bound that reach:

- Its *payload* - the request file. Bounded by the allow-list (one command), by the agent's own
  `ProbeLimits` (target count, probe volume, intervals - finding F3) and by `net_guard` (destination
  classification - finding F2), all of which still apply to an elevated caller. It cannot become a
  general run-as-admin oracle, which is the property the allow-list exists to hold.
- Its *arguments* - `--request <path> --digest <sha256>`, which arrive on the command line of a
  process the attacker chose to have elevated and are not covered by anything above. This section
  previously claimed the payload bound alone, which was **not true as first shipped**: `--request`
  was used unvalidated for a `remove_file` that ran with the administrator token before the loaded
  request was even inspected, so approving the prompt deleted whatever file the attacker named
  (`--digest 0` was enough). Fixed 2026-09-26. `consent::request::validate_request_path` now runs
  **before any filesystem operation** and accepts only the `<32 hex>.json` leaf the app's own
  `RequestFile::create` mints, and the single-use delete happens only once `load_request` has
  returned `Ok` - so a file must both carry that name shape and hash to the digest fixed at approval
  before the helper touches it. Regression test:
  `consent::helper::tests::a_path_outside_the_single_use_name_shape_is_refused_and_never_deleted`,
  which asserts the file *still exists* afterwards, not merely that the exit code reads as a
  refusal (it always did - `BadDigest` - while the file was being deleted anyway).

  The parent directory is deliberately **not** compared against `std::env::temp_dir()`: the elevated
  child need not share the app's `%TEMP%` (over-the-shoulder elevation runs it as another account
  entirely), so that check would refuse legitimate requests while adding nothing against an attacker
  in the user's own session, who can write to the app's request directory regardless. The name shape
  plus the digest-before-delete ordering is what carries the property.

**Open, and worth fixing before release:** `uplink-agent.exe` carries no version resource and is not
Authenticode-signed (`scripts/ci/release-publish.sh` says so explicitly). The consent dialog
therefore reads "Do you want to allow this app from an unknown publisher to make changes to your
device?" with the program shown as the file name and path and the publisher as "Unknown". That is
the weakest part of this flow: it is exactly the dialog users are trained to click through, and a
file description plus a code-signing certificate would let a user tell this prompt from an
impostor's. Recorded as a follow-up; it is a packaging change, not a change to the mechanism here.

### Tests

**Since item 20-13** the load-bearing tests are
`consent::request::tests::the_helper_performs_nothing` (every reachability command, `UpsertTarget`
included, is refused by the empty allow-list itself), `widening_the_allow_list_alone_still_performs_nothing`
(re-adding the rows moves the refusal to the `Privileged` class check - `NotPrivileged`, formerly
`NotEgress` - and never yields a performable action),
`consent::helper::tests::a_genuine_request_is_consumed_and_refused_and_nothing_is_performed` (a
correctly digested request never reaches the dispatcher) and
`elevation::tests::only_mirrored_allow_list_commands_reach_a_prompt` in `ui/src-tauri` (nothing
reaches a prompt). `agent_outcomes_map_to_distinct_exit_codes` now tests
`DispatchOutcome::exit_code_and_audit_text` directly and `unknown_command_fields_never_reach_the_agent`
tests the decoder directly, since nothing is performable end to end. The names below are the item
19-8 suite as it stood; `an_allow_listed_command_is_the_only_thing_the_helper_will_perform`,
`widening_the_allow_list_is_what_changes_the_answer`, `a_local_setting_command_is_refused_even_when_allow_listed`
and `an_approved_request_is_performed_once_and_the_file_is_consumed` were replaced by the tests above,
and the frontend hook and modal suites for the inline flow were removed with it.

`consent::request::tests::an_allow_listed_command_is_the_only_thing_the_helper_will_perform` was the
load-bearing one: `RunNow` is a real, `Egress`-classified, consent-gated reachability command that
the same code path could otherwise perform, so it is refused by the allow-list alone rather than by
a decode failure or the class check. Revert-checked on 2026-09-26 by deleting the allow-list check
in `approve_with`: four tests failed - that one,
`widening_the_allow_list_is_what_changes_the_answer`,
`consent::helper::tests::a_command_outside_the_allow_list_never_reaches_the_dispatcher` (by the test
dispatcher panicking on being reached at all) and
`the_json_the_app_writes_is_the_contract_the_helper_parses`, which pins the cross-crate envelope
using a `RunNow` payload and so asserts `Err(NotAllowed { .. })` too (`request.rs:526`) - and all
passed again once it was restored.

Alongside it: `a_local_setting_command_is_refused_even_when_allow_listed`,
`malformed_and_unknown_field_payloads_are_refused`, `unknown_command_fields_never_reach_the_agent`,
`a_stale_or_future_request_is_refused`,
`consent::helper::tests::a_request_substituted_after_approval_is_refused_and_nothing_is_performed`
(the anti-substitution property), `a_truncated_file_is_refused_and_an_approval_cannot_be_replayed`,
`an_unelevated_helper_performs_nothing`, `agent_outcomes_map_to_distinct_exit_codes`,
`a_path_outside_the_single_use_name_shape_is_refused_and_never_deleted` and
`a_digest_mismatch_leaves_the_file_where_it_was` (both assert the file is *still there*, which is
the argument-surface property above), `an_expired_request_reports_expiry_not_a_security_refusal`,
`request::tests::only_the_apps_own_request_file_name_shape_is_accepted`, the
`consent::audit` tests (including `an_untrusted_existing_directory_drops_the_line`,
`a_field_value_cannot_forge_another_field` and
`line_breaking_characters_cannot_forge_an_extra_row`),
`secure_dir::tests::a_user_owned_directory_is_not_a_trusted_directory`, `cli::tests::parses_elevated_consent_and_requires_both_arguments`,
`ui/src-tauri/tests/command_acl.rs::only_the_main_window_can_raise_an_elevation_prompt` (a widget
window can never raise a prompt: the resolved ACL and `scope::require_main` are both asserted), the
`elevation` unit tests in `ui/src-tauri` (only exit code 0 reads as success; the digest covers every
byte; the request file is removed on drop; the launch never routes through a shell;
`a_payload_the_helper_always_rejects_never_costs_a_prompt` and
`an_expired_request_is_reported_as_expiry_not_as_a_refusal`), and the Vitest
suites for the modal, the hook and the guidance copy.

The envelope is a cross-crate contract that cannot be shared as a type (`uplink-ui` deliberately
does not depend on `uplink-agent`), so the same literal JSON is pinned from both sides:
`the_request_shape_matches_the_helpers_contract` (`ui/src-tauri`) and
`the_json_the_app_writes_is_the_contract_the_helper_parses` (`uplink-agent`). Drift fails closed -
the helper would refuse every request - but it would only show up on a real elevated run, which is
why both tests exist.

Their limit is worth stating: they pin **one** literal from both sides, so they catch a rename, a
reorder or a removal, but they would **not** catch an *optional, serde-defaulted* field added on the
agent side. The literal still parses (the field defaults), the app still produces the literal, and
both tests stay green while the UI never sends the field at all - which for an envelope read by an
elevated process means a new input that nothing exercises. Adding a field to `ElevatedRequest`
therefore needs the literal on both sides updated in the same change, not just a green suite.

### Not verifiable without a real elevated run

The UAC prompt itself cannot be unit-tested, and nothing below was exercised: the consent dialog
appearing and its exact wording; `ShellExecuteExW` returning `ERROR_CANCELLED` when it is dismissed;
the elevated child's token satisfying both `WindowsAuthorizer::granted_tier` (it must still carry
the INTERACTIVE SID when AppInfo creates it in the user's session) and `ConsentGate::check`; the
helper reaching the agent's pipe and the target actually appearing; `SW_HIDE` suppressing the
console window; and the helper's ability to write the audit file under `%ProgramData%\ArcaneUplink`.

## Verified clean

Each item below was reviewed and holds as designed.

- **Named pipe ACLs.** Protected DACL, SYSTEM/Administrators full control, Interactive Users get
  read + `FILE_WRITE_DATA` but *not* `FILE_CREATE_PIPE_INSTANCE`, so no user can create a rival
  server instance; Everyone/Anonymous are never granted
  (`crates/uplink-proto/src/transport/policy.rs:27`, `:47`; tests at `policy.rs:109`,
  `transport/windows.rs:698`). SDDL injection through the process SID is blocked by
  `is_well_formed_sid` (`policy.rs:66`).
- **Remote clients and squatting.** `reject_remote_clients(true)` and `first_pipe_instance` on bind,
  with a replacement instance created before the current one is released so the name never
  disappears (`transport/windows.rs:448`, `:488`, `:523`).
- **Windows peer identity.** Impersonation is held only long enough to open the thread token, with
  `OpenAsSelf=true` (anonymous-level clients fail), and a revert guard that aborts the process if
  `RevertToSelf` fails (`transport/windows.rs:78`, `:175`).
- **Client-side agent authentication.** Both transports verify the server's identity before use, and
  release builds of the UI use `ServerTrust::Privileged` (`transport/policy.rs:79`,
  `transport/windows.rs:596`, `transport/unix.rs:216`, `crates/uplink-host/src/ipc/client.rs` `server_trust`).
- **Elevated console agent (item 18-1, added 2026-09-25).** `console --privileged` lets a developer
  run a non-service agent with `PrivilegeMode::Privileged`, but only after refusing to start unless
  the process token is genuinely elevated (`crates/uplink-agent/src/elevation.rs`). The resulting
  process gets `BUILTIN\Administrators` as its default pipe owner, which
  `windows_server_owner_trusted` (`transport/policy.rs:79`) accepts unconditionally for both
  `ServerTrust::Privileged` and `PrivilegedOrCurrentUser` - so this pipe is indistinguishable from a
  SYSTEM service's at the transport-trust layer; both satisfy the same BA/SY owner check. This grants
  no privilege an Administrator lacked: the same account can already install and start the service
  (see "Windows service registration" above). Test gap: no test proves *live* acceptance of an
  elevated-Administrator-owned pipe by a release-mode UI build; it is asserted only by an inline
  comment in `privileged_trust_refuses_a_user_owned_pipe_server`
  (`crates/uplink-proto/src/transport/windows.rs:751`), which skips its own assertion when the test
  process happens to run as SYSTEM rather than exercising the BA case directly. Recorded as a
  deferred item below.
- **Unix socket creation.** Mode 0660 plus group ownership, refuses to replace a non-socket or a
  live socket, removes only stale sockets (`transport/unix.rs:35`, `:85`).
- **Peer credentials and polkit.** `SO_PEERCRED` captured at accept together with
  `/proc/<pid>/stat` start time, and the polkit subject is pinned to that (pid, start-time) pair,
  defeating PID reuse (`transport/unix.rs:131`, `crates/uplink-agent/src/polkit.rs:44`). Missing
  bus, timeout, error, or an unidentifiable process all deny (`polkit.rs:76`,
  `crates/uplink-agent/src/authz.rs:184`). Separate `configure`/`act` actions only - no
  `dev.arcaneuplink.manage` reference exists anywhere in the tree.
- **Authorisation middleware ordering.** `Act` is refused *before* pillar lookup and body decoding;
  the declared tier must equal the tier derived from the decoded body, so a `Configure` command
  cannot be smuggled under a `Read` label; unknown pillars and undecodable bodies are rejected
  (`crates/uplink-agent/src/dispatch.rs:241`, `:281`).
- **`Act` tier exposes nothing.** No pillar command enum has an `Act` namespace, no command derives
  `PermissionTier::Act`, and every `Act`-labelled request or subscription is refused for every
  pillar name and every caller tier - `Unimplemented` for a caller the authorizer would grant
  `Act`, `PermissionDenied` otherwise. Regression tests:
  `crates/uplink-agent/tests/act_tier_surface.rs` (added by this review),
  `crates/uplink-agent/tests/ipc_transport.rs:272` and `:288` (live transport, real platform
  authorizer), `crates/uplink-agent/src/dispatch.rs:415`.
- **No enforcement surface exists.** No kill/priority/block/throttle command exists in the proto,
  agent or collectors; only design notes (`crates/uplink-core/src/action.rs:1`) and disabled UI
  catalogue entries (`ui/src/features/alerts/lib/actionsRegistry.ts:14`). Item 3-1's scope removal
  holds - no scope drift to report.
- **Handshake.** Pre-authorisation frames are capped at 4 KiB (`crates/uplink-proto/src/codec.rs:19`),
  magic and version are checked, peer identity is resolved and admitted before the accept reply, and
  the agent closes after a rejection (`crates/uplink-proto/src/handshake.rs:111`,
  `crates/uplink-agent/src/session.rs:59`).
- **Frame decoding robustness.** Length is validated from the prefix before any payload is buffered,
  initial capacity is clamped to 64 KiB regardless of the advertised length, truncation is detected,
  and MessagePack decode failures become `BadRequest` responses, never panics; the decode path
  contains no `unsafe` (`crates/uplink-proto/src/codec.rs:70`, `:130`; agent-side at
  `dispatch.rs:97`). Envelope version mismatches close the connection (`session.rs:169`).
- **UI is not trusted for authorisation.** The router's tier guard is explicitly a client-side UX
  guard (`crates/uplink-host/src/ipc/` router and `widgets/scope.rs`); the agent independently
  decodes, re-derives the tier and re-authorises every request and subscription
  (`dispatch.rs:241`). The degraded fallback runs unprivileged collectors in the UI process and
  serves reads only, with no persistence (`crates/uplink-host/src/ipc/` fallback).
- **Secrets over IPC.** `Secret`'s `Debug` is redacted (`crates/uplink-proto/src/alerts.rs:270`),
  `ChannelView` reports only `secret_set` (`alerts.rs:262`, `alerts/service.rs:194`), `ChannelConfig`
  has no secret-carrying field, and the single secret-adjacent log site logs the channel id and the
  error, not the value (`alerts/service.rs:304`). The only leak path is F1's error strings. (Later
  superseded: `ChannelConfig` did carry access-granting fields, see F6.)
- **Kernel-driver surface removed.** The agent no longer integrates a kernel driver. Windows CPU
  temperature comes from the firmware ACPI thermal zones through the
  `\Thermal Zone Information(*)\Temperature` PDH counter
  (`crates/uplink-collectors/src/resources/windows/thermal_zone.rs`), which needs no elevation and
  exposes no IOCTL or driver-module path.
- **Windows service registration.** `install`/`uninstall` require an elevated token
  (`crates/uplink-agent/src/service_windows.rs:237`, `:254`), the service is LocalSystem
  `OWN_PROCESS` auto-start, and the ImagePath is escaped and quoted by `windows-service` 0.8.1
  (`windows-service-0.8.1/src/service.rs:460`) - no unquoted service path issue. The installer sets
  owner `BUILTIN\Administrators` and a protected DACL on ProgramData before first start so the
  agent's own trust check accepts it (`packaging/windows/scripts/common.ps1:29`,
  `postinstall.ps1:30`).
- **Secure directory handling (Windows).** Reparse points are never followed, untrusted owners are
  renamed aside, the DACL is protected from inheritance, and creation failures are surfaced rather
  than trusted - so the service refuses to start rather than writing into an attacker-prepared
  directory (`crates/uplink-agent/src/secure_dir.rs:67`). This closes the classic
  symlink/junction TOCTOU on the logs and custom data directories; no other agent-side path is
  derived from client input (there is no export/report path surface yet - item 5-2 is unimplemented).
- **systemd hardening.** Ambient capability set limited to `CAP_BPF CAP_PERFMON CAP_NET_RAW
  CAP_NET_ADMIN` with a matching bounding set, `NoNewPrivileges=yes`,
  `MemoryDenyWriteExecute=yes`, `ProtectSystem=strict`, `RestrictAddressFamilies`,
  `SystemCallFilter=@system-service bpf perf_event_open`, `PrivateDevices`, `DeviceAllow=`
  (`crates/uplink-agent/dist/linux/arcane-uplink-agent.service`). The polkit rule grants the agent
  account only `org.freedesktop.policykit.check` (`dist/linux/50-arcane-uplink.rules`). Since item
  12-4 it also lets that account start `arcane-uplink-update.service` and nothing else - see "In-app
  updates", B12.
- **Supply chain.** `deny.toml` denies unknown registries/git sources, yanked crates and
  copyleft licences, with each exception annotated; `uplink-ebpf`'s dual MIT/GPL-2.0 is isolated
  outside the workspace (`deny.toml`). No committed signing key material: `packaging/windows/dev-keys`
  contains only `.gitkeep` and its contents are git-ignored (`packaging/windows/.gitignore:4`).
- **`unsafe` inventory.** 22 files contain `unsafe`, concentrated in Win32/eBPF/raw-socket FFI; the
  highest-risk block (the pipe/DACL code, 24 uses) carries per-call SAFETY comments, owns every
  handle through RAII wrappers, and frees Win32-allocated descriptors exactly once
  (`transport/windows.rs:65`, `:317`, `:366`). No `unsafe` appears in any code path that parses
  untrusted IPC input.

## Deferred

| Item | Why | Owner |
|---|---|---|
| `cargo-fuzz` targets + committed corpus for the `uplink-proto` decoder (plan step 3) | Needs `cargo-fuzz` and a nightly toolchain, which are not part of this repo's toolchain pin (`rust-toolchain.toml`); out of budget for a static review pass. Decoder robustness is argued above (length-before-alloc, no `unsafe`, decode errors mapped to `BadRequest`) but not fuzz-proven. | new follow-up item (suggest 4-3a), or fold into 4-4 |
| Tauri updater signature verification test (plan step 9) | Superseded 2026-09-21: updates are installed by the agent, not the Tauri updater plugin (still not configured). Signature verification is tested in `crates/uplink-agent/src/updates/verify.rs` and the installer suites - see "In-app updates". A live end-to-end upgrade needs two releases signed with the production key. | 12-8 (manual VM checks) |
| Live verification of the Windows service install (writable-directory check on the resolved `ImagePath`, live DACL under LocalSystem, service start) | Requires elevation and a real install; this review performed no elevated operations. Static checks (quoting, install-dir ACL, ProgramData SDDL) are done. | 4-1 install test script |
| Live polkit prompt / group-membership behaviour on a real desktop | Needs a live Linux desktop session; not available here. | 4-2 / user |
| Per-app firewall (item 5-3) authorisation boundaries | Design notes only, not scheduled - no `Act` surface exists to review. The pattern any future `Act` item must follow is recorded above (independent authorisation at the point of the privileged call, never trusting IPC connectivity or a UI confirmation dialog). | 5-3 |
| Live test proving a release-mode UI accepts an elevated `console --privileged` agent's BA-owned pipe | Needs a real elevated process and a release UI build; currently only argued statically (see "Elevated console agent" above) and asserted by an inline comment in `privileged_trust_refuses_a_user_owned_pipe_server`. | 18-3 follow-up |

## Verification performed

- `crates/uplink-agent/tests/act_tier_surface.rs` added; `cargo test -p uplink-agent --test
  act_tier_surface`: 3 passed, 0 failed.
- `cargo test -p uplink-agent` (full crate): 87 passed, 1 failed -
  `runtime::persistence::installs::tests::reliability_records_round_trip_newest_first_without_duplicates`
  fails with `UNIQUE constraint failed: reliability_events.provider,
  reliability_events.source_record_id` (`crates/uplink-agent/src/runtime/persistence/installs.rs:407`).
  Pre-existing and unrelated to this review: it reproduces when run alone (`--exact`, 0 passed /
  1 failed) and single-threaded, it is a unit test inside the crate in code owned by item 2-13, and
  this review added only a separate integration-test binary.
- Static review with `file:line` citations as listed above; no elevated operation, no behaviour
  change, no fix implemented.

## Status update: M2 and L4

- M2 (eBPF object override): `UPLINK_EBPF_OBJECT` at runtime is honoured only in debug builds
  (`ObjectSource::select` in `crates/uplink-collectors/src/network/linux/ebpf/object.rs`); release
  builds ignore it and log a warning. The compile-time variable used by the Linux/Docker release
  build to embed the object is unchanged. Resolved.
- L4 (DLL search order): both binaries call `uplink_core::dll_search::harden()` first in `main`
  (`SetDllDirectoryW("")` then `SetDefaultDllDirectories(SYSTEM32 | APPLICATION_DIR)`), and both
  link with `/DEPENDENTLOADFLAG:0x800` (System32 for load-time imports) via `build.rs`. Resolved;
  the install test script check suggested above is not added.

## Events settings

The host-change watcher runs as LocalSystem (root on Linux) and opens every `system_files.extra_paths` entry with that token, so the events `SetWatchPaths` command decides what the agent reads and, on Windows, which host it authenticates to. Its ignores and the System file changed setting decide whether tampering with watched files shows in the event log; `SetSettings` carries every other kind's switch and criticality and the throughput thresholds

- **Two commands.** `SetWatchPaths(WatchGuard)` carries `system_files` and the System file changed setting (each optional, absent keeps the stored value) and is `Privileged` in `ConsentPolicy::TABLE` whatever it carries. `SetSettings` is `LocalSetting`; `EventsService` refuses it with `BadRequest`, for every caller on both platforms, when its `system_files` differ from the stored ones or it turns System file changed off or lowers it, so a client cannot carry those changes through the cheaper class. Turning System file changed on or raising it stays possible through `SetSettings`
- **Consent class (Windows).** `ConsentGate::check_watch_paths` requires an elevated administrator or SYSTEM for `SetWatchPaths`; when silencing System file changed is the only change, the refusal carries `NEEDS_ELEVATION_TO_SILENCE_SYSTEM_FILES`, which names the kind. `SetSettings` still goes through `ConsentPolicy::event_settings_class` and `ConsentGate::check_event_change`, which keep classifying a path change or silencing System file changed as `Privileged` behind the `BadRequest` refusal; every other kind's switch and criticality in either direction, the throughput thresholds and an unchanged payload are `LocalSetting` (see the decisions below). `EventsService` classifies and stores both commands under one lock, so a request is judged against the settings it replaces; `MarkRead`/`MarkAllRead` go through `ConsentGate` as `LocalSetting`
- **Linux.** The dispatcher picks the polkit action from the command before the pillar sees the stored settings: `SetWatchPaths` uses `dev.arcaneuplink.configure` (`auth_admin`), `SetSettings`, `MarkRead` and `MarkAllRead` use `dev.arcaneuplink.configure-egress` (`allow_active=yes`, see F4). `ConsentGate` does not enforce on Linux, so the `BadRequest` refusal in `SetSettings` is what keeps paths and silencing System file changed behind `auth_admin` there
- **Path rules.** `PathStyle::problem` (applied by `EventSettings::validate_for`, so refusals are `BadRequest`): Windows accepts drive-letter paths only and refuses UNC (`\host\share`, `\host@80\x`, `//host`), device (`\.\`), verbatim (`\?\`) and NT (`\??\`) forms; Linux refuses relative paths and anything under `/proc`, `/sys` or `/dev`; both refuse `.` and `..` components
- **Watcher checks.** `WatchList` drops stored entries that fail the same rules (settings saved before them), and `UserPathGuard` walks each user path one prefix at a time before arming, reading each symbolic link or junction without following it. A link whose target fails the rules, a rooted target without a drive (possibly an NT path), an unreadable link or more than 16 links leaves the path unarmed with a warning. The file system can still change between the check and arming; only an elevated administrator can choose the paths
- **Curated entries cannot be ignored.** `WatchList::accepts` matches the curated list before applying the user's ignores, so `hosts`, drivers, scheduled tasks, the all-users StartUp folder and the Linux equivalents always report
- **Audit.** Every accepted `SetSettings` or `SetWatchPaths` writes one `info` line with the caller's `UserKey` (`win:<SID>` or `unix:<uid>`), the class and the changed sections (path list entry counts, kinds turned on or off including System file changed, criticality changes, threshold); consent refusals and `SetSettings` requests refused for needing `SetWatchPaths` write a `warn` line. Path values are not logged

### Decision: turning event types off or lowering them is a local setting (2026-12-03)

Until 2026-12-03 turning any kind off or lowering any kind's criticality was `Privileged`, on the grounds that it hides what the log is meant to show. In practice that made the Event types page demand "Run Arcane Uplink as administrator" for agent-local display and routing settings that never change what the LocalSystem watcher reads or which endpoint the agent contacts. On 2026-12-03 the user chose to make those changes `LocalSetting` for every kind except System file changed: it is the one kind whose silencing hides tampering with watched files, so turning it off or lowering it keeps its elevation, while turning it on or raising it does not. `extra_paths` and `ignore_paths` are unchanged and stay `Privileged`.

Residual risk, accepted: on a shared or multi-user host one unelevated interactive user can turn off or lower any other kind for everyone on the machine (installs, devices, hardware, network, reachability, agent version), so another user stops seeing or being notified of those events. It does not hide changes to watched system files, does not touch what SYSTEM reads, and another user can reverse it. Mitigated by the audit line, which still records the caller and every kind turned off or lowered. Linux follows the same split since the `SetWatchPaths` decision below. Tests: `authz::tests::event_settings_class_guards_paths_and_the_system_file_signal`, `an_event_change_refusal_names_system_files_only_when_they_are_the_reason` and `events::service::tests::an_unelevated_windows_user_may_quieten_ordinary_kinds_and_is_audited`

### Decision: the system-file watch moves to its own command, SetWatchPaths (2026-12-03)

On Linux the dispatcher classifies a request before the events pillar can compare it with the stored settings, so the whole of `SetSettings` had to stay `Privileged` there and every event type change asked for `auth_admin`, unlike Windows. On 2026-12-03 the user chose Linux parity through a new `Privileged` command, `SetWatchPaths`, and added the `ConsentPolicy::TABLE` row `events/SetWatchPaths`. It carries only what the 2026-12-03 decision above keeps elevated: the watched and ignored paths, and the System file changed setting, because on Linux that setting would otherwise travel unprotected in `SetSettings`. `SetSettings` became `LocalSetting` on both platforms and is refused with `BadRequest` when it changes either.

Residual risk, accepted: an older client that changes paths or silences System file changed through `SetSettings` now gets `BadRequest` instead of an elevation prompt or refusal, so the user cannot make that change until the client sends `SetWatchPaths`; nothing is weakened. Tests: `authz::tests::every_configure_command_is_classified`, `privileged_rows_are_exactly_the_standing_machine_wide_changes`, `request_class_matches_the_pillars_own_classification`, `an_event_change_refusal_names_system_files_only_when_they_are_the_reason`, `events::service::tests::set_settings_refuses_paths_and_silencing_system_files_for_every_caller`, `set_watch_paths_needs_an_elevated_windows_token`, `set_settings_with_the_stored_paths_and_system_files_is_accepted` and `a_linux_caller_changes_paths_through_set_watch_paths`

## GeoIP database downloads

The agent downloads the DB-IP Lite City and ASN databases itself, as LocalSystem on Windows and as the agent account on Linux, from the fixed host in B14: at startup and when a database is over 35 days old (checked every 6 h) while unattended downloads are on, which is the default, and whenever `RefreshGeoip` asks. Each request is an HTTPS GET of a URL built from a compile-time base and the current or previous month; it carries no caller data, cookies or credentials, only the `arcane-uplink-agent/<version>` user agent, so the DB-IP server learns the machine's public address, the agent version and when it checks

- **Commands.** `agent` `SetGeoipDownload { enabled }` persists the setting (`settings_key("agent", "geoip")`) and applies it; `RefreshGeoip` starts a download whatever the setting says and replies `Updating` at once. `Read(Geoip)` returns the setting and the state. Neither command carries a URL, path or file
- **Consent class.** Both are `LocalSetting` in `ConsentPolicy::TABLE` (rows `agent/SetGeoipDownload` and `agent/RefreshGeoip`), so any interactive Windows user and, on Linux, any socket-group member in an active session (`dev.arcaneuplink.configure-egress`) may run them; a non-interactive Windows token is still refused by the tier gate. They match updates `CheckNow` and `SetSettings`: the destination is fixed, the default already makes the same request, and switching it on only restores the default
- **Repeats.** `RefreshGeoip` keeps a database installed less than `MANUAL_REFRESH_MIN_AGE` (10 minutes) ago, refreshes are serialized and coalesce while one is pending, so a caller who repeats the command causes at most one download of each database per 10 minutes. An unreadable database is always replaced
- **What is installed.** A download over 256 MiB, or one that does not decompress, open as an mmdb or answer a test lookup, is discarded and the installed file kept (`UpdateFailed`). The file is parsed by the `maxminddb` reader inside the agent; there is no publisher signature or checksum (M3)

Residual risk, accepted on 2026-12-03 with the classes: on a shared or multi-user host one unelevated interactive user can turn unattended downloads off for everyone, leaving country, city and ASN data to age or stay missing, or turn them back on; another user can reverse either. Any interactive user can make the agent contact the DB-IP host now rather than at its next check. Tests: `authz::tests::geoip_downloads_are_a_local_setting_on_both_platforms`, `every_configure_command_is_classified`, `privileged_rows_are_exactly_the_standing_machine_wide_changes` (unchanged), `runtime::geoip_provisioner::tests::a_manual_refresh_keeps_databases_installed_minutes_ago` and `the_download_setting_is_persisted_and_survives_a_restart`

## Removal of the elevated consent helper (2026-12-02)

The "In-the-moment elevation consent" section and boundary B13 above are historical. The per-action UAC helper (B19, "Per-action UAC helper (Windows)") reuses its reviewed shape for entity actions. The inert `uplink-agent elevated-consent` subcommand, `crates/uplink-agent/src/consent/` (allow-list, request parsing, helper and its audit log) were deleted: nothing launched the helper since the Tauri host was removed, its allow-list was empty, and a future edit re-adding a row would have re-opened B13. `uplink-agent elevated-consent` now fails as an unknown command (`cli::tests::elevated_consent_is_an_unknown_command`). `ConsentGate` and `ConsentPolicy` in `authz.rs` are unrelated and unchanged.

## Elevated desktop app (Windows, 2026-12-04)

The UI can run as an elevated administrator on Windows in two ways. Both end in the same relaunch: `ShellExecuteExW` with the `runas` verb starts the same executable through a UAC prompt with `--replace-pid <pid> --no-elevate` and the launch's route (`crates/uplink-app/src/platform/elevation.rs`), and the unelevated instance releases the single-instance socket and exits once the elevated one owns it (`single_instance::hand_over`).

- **On demand.** A `Failure::Denied` toast offers "Run as administrator" only in an unelevated administrator's process (`AdminAccess::Administrator`) that was not started with `--no-elevate` (`startup::can_request_elevation`). A standard user is not offered it, for the same over-the-shoulder reason as below
- **Always.** Settings > OS "Always run as administrator" (`UiConfig::run_elevated`, default off) relaunches at start (`startup::elevate_at_start`). It runs only after the single-instance guard is held, so a launch that merely forwards to a running instance never prompts, and holds back the main window, tray icon and widgets until the handover ends. A cancelled prompt continues unelevated with an info toast. The setting is offered, and acted on, only for an administrator whose token is the limited half of a UAC split token (`AdminAccess`); a standard user is never prompted at start, because over-the-shoulder credentials would start the app as a different account

**What changes at the agent.** Nothing in the agent changes: it still re-derives the tier and the consent class from the caller's token for every request (B8). An elevated UI presents an elevated administrator token, so every `Privileged` command passes F4's gate with no per-change prompt. With "Always run as administrator" the only consent point for those changes is the prompt at start. With launch at sign-in on as well, a sign-in start through the scheduled task below has no prompt at all: the consent point becomes the one UAC prompt that let an elevated instance register the task.

**Sign-in task.** Windows never elevates a Run key or Startup folder launch, so with both "Always run as administrator" and "Start Arcane Uplink when I sign in" on, the HKCU Run entry is replaced by a Task Scheduler task (`crates/uplink-app/src/platform/autostart.rs` `SignInTask`, decisions in `LoginPlan`):

- **Shape.** `\Arcane Uplink\Start at sign-in <user SID>`, one per user since task names are machine-wide. Logon trigger and principal for that SID only, `InteractiveToken` (runs only while the user is signed in; no password is stored), `HighestAvailable`, no execution time limit, battery conditions off, `AllowStartOnDemand` false. The action is the running executable, quoted, with `--autostart`; a path containing `%` is refused because Task Scheduler expands environment variables the user controls
- **Who can change it.** The task's own security descriptor is `D:P(A;;FA;;;BA)(A;;FA;;;SY)(A;;FR;;;<user SID>)`: it is meant to let the user's unelevated processes read it, so Settings can show the true state (a task they cannot read looks absent; not verified live), and not change, delete or run it. Only an elevated instance (`AdminAccess::Elevated`) creates or deletes it. An unelevated instance leaves the Run entry in place (so sign-in still works, with a UAC prompt) and offers "Run as administrator"; the next elevated start completes the change (`startup::State::sync_at_start`). Turning launch at sign-in off while unelevated changes nothing and says so, so the switch never shows off while an elevated sign-in start remains. Resetting preferences turns the setting off and swaps the task back for the Run entry the same way
- **How it is written.** `schtasks.exe` is run by full path from the registry's `SystemRoot` (`HKLM`, administrator-only), not the `SystemRoot` variable. The XML definition goes through a new file (`create_new`) in `%SystemRoot%\Temp`, where by default unelevated users can create files but cannot open one an administrator created; the user's own temp folder would let a same-user process swap the definition between the write and `schtasks` reading it
- **Removal.** The uninstaller (`preuninstall.ps1` `Remove-UplinkSignInTask`, through `UPLINK_HOOK_PREUNINSTALL`) deletes every task in `\Arcane Uplink` and the folder, for all users. Left behind, a task would start whatever later appears at the removed install path, elevated, which matters for an install outside Program Files whose parent folder users can write. The interactive installer's default "uninstall before installing" runs the same hook, so such an upgrade drops the task and the user turns launch at sign-in on again; silent in-app updates do not run the uninstaller and keep it

**Residual risk, accepted with the setting (user decision 2026-12-03).**

- **Attack surface.** The whole UI runs elevated: iced and wgpu, the GPU driver's user-mode DLLs, file dialogs, CSV/JSON exports and incident reports, and any browser started to open a link. DLL search-order hardening (L4) still runs first in `main`
- **Same-user inputs.** The elevated process reads files that medium-integrity code of the same user can write: `ui.json` (including `run_elevated` itself), the widget layout and user themes under the per-user app config directory. A parser bug in those becomes a way from medium to high integrity once the user has consented at start. Malware running as the user can turn the setting on, but nothing changes until the user accepts a UAC prompt naming Arcane Uplink. After that, with launch at sign-in on, the elevated instance registers the sign-in task and every later sign-in starts the app elevated with no prompt, reading those files: one consent turns into a standing medium-to-high path at each sign-in
- **Writes into user-writable folders.** The elevated process writes `ui.json`, its `.bak` backup on reset, the app log, the widget layout and exports into folders the unelevated user controls. A junction or hard link planted there could redirect such a write. Not mitigated: neither `uplink-app` nor `uplink-host` checks these paths for reparse points
- **Single-instance socket.** The elevated instance's pipe keeps an explicit medium integrity label so a later unelevated launch can still reach it. Any same-user process can therefore ask the elevated window to show itself on a route (`show [route]`, the only verb); it cannot send other requests
- **UIPI.** Unelevated processes cannot send input or most window messages to the elevated window, so dragging files from an unelevated Explorer may not work; not verified for this app

Tests: `shell::startup::tests::the_run_elevated_setting_relaunches_only_an_unelevated_launch_allowed_to_elevate`, `admin_access_follows_the_platform_and_the_token`, `a_start_up_handover_keeps_the_launch_route_and_autostart`; `shell::app::tests::elevation::the_setting_relaunches_at_start_with_the_launch_args_and_holds_the_window`, `an_abandoned_start_up_handover_releases_what_it_held`, `a_cancelled_start_up_prompt_continues_unelevated_with_an_info_toast`, `nothing_relaunches_at_start_when_the_setting_is_off_or_elevation_is_unavailable`; `features::settings::startup::tests::run_elevated_is_offered_only_to_a_windows_administrator`; `config::tests::run_elevated_defaults_off_for_an_older_file_and_round_trips_on`; `shell::startup::tests::elevation_is_offered_only_to_an_unelevated_administrator`. Sign-in task: `platform::autostart::tests` (task XML, quoting, SID check, schtasks arguments, `LoginPlan` swaps, uninstaller wiring) and `features::settings::startup::tests::an_elevated_instance_swaps_the_login_entry_for_the_task_and_back`, `an_unelevated_administrator_keeps_the_login_entry_and_is_offered_elevation`, `turning_off_without_elevation_keeps_the_task_and_says_why`, `an_elevated_start_completes_the_change_an_unelevated_instance_left`, `resetting_preferences_retires_the_sign_in_task`; Pester `packaging/windows/tests/SignInTask.Tests.ps1`. Not verified live: no UAC prompt was shown, no elevated instance was started and no scheduled task was created or deleted while writing this section.

## CPU package temperature through PawnIO (Windows, 2026-12-08)

Windows exposes the CPU's digital thermal sensor only through model-specific registers (Intel) and the SMN thermal register (AMD Zen), both ring 0. The agent reads them through PawnIO, a third-party GPL-2.0-or-later kernel driver that runs signed Pawn modules, instead of WinRing0 (CVE-2020-14979, on Microsoft's vulnerable driver blocklist), which is never bundled or loaded. This adds boundary B15.

**New kernel attack surface.** Installing PawnIO adds a demand-start, root-enumerated kernel driver (`PawnIO` service, device `\Device\PawnIO`) to the machine for as long as it stays installed, independent of Arcane Uplink. Its device ACL comes from its INF and admits only SYSTEM and Administrators; PawnIO 2.2.0 can be reconfigured to admit others, which Arcane Uplink never does. The official edition only loads modules signed with its author's key; any code an administrator can already run could load the same signed modules, so the driver gives an administrator nothing they could not already get by loading a driver. Bugs in the driver or a signed module are kernel bugs; that risk is accepted only by users who opt in (installer checkbox, `/CPUTEMP=1`, or the in-app action, all off by default).

**Agent side.** `CpuDieTemperatureSource` (`crates/uplink-collectors/src/resources/windows/cpu_die_temp.rs`):

- Built only by `WindowsResourceSampler::new` when `PrivilegeMode::Privileged` and no virtual machine is detected; the unprivileged in-app fallback never builds it (`the_unprivileged_fallback_never_builds_the_pawnio_source`)
- No IPC command, setting or tier reaches it. The sampler thread calls exactly two module functions with fixed arguments: `ioctl_read_msr` for `IA32_TEMPERATURE_TARGET` (0x1A2) and `IA32_PACKAGE_THERM_STATUS` (0x1B1), or `ioctl_read_smn` for `THM_TCON_CUR_TMP` (0x59800). Module write functions are never called. The only thing an IPC caller sees is the resulting reading and the capability reason string
- Loads `IntelMSR.bin` or `AMDFamily17.bin` from `pawnio\` next to the agent executable (the administrator-only install directory, ACL set by `postinstall.ps1`) and refuses a blob whose SHA-256 differs from the digest pinned in the source (PawnIO.Modules 0.2.12); PawnIO then checks the module signature itself
- Refuses to run unless `SystemCodeIntegrityInformation` reports code integrity on with neither test signing nor debug mode, the only configurations in which the test-signed "Unrestricted" edition (unsigned modules) could have loaded
- Opens the device with `\?\GLOBALROOT\Device\PawnIO`. The AMD SMN index/data access takes the `Global\Access_PCI` mutex when another monitor created it (open only, never created, so the agent creates no object other processes could squat on or hold); a mutex held for more than 50 ms skips that sample

**App side.** "Enable CPU temperature" on Resources > Temperatures runs `$INSTDIR\pawnio\PawnIO_setup.exe -install -silent` through `Elevation::run_elevated` (`ShellExecuteExW`, `runas`, hidden window), the same mechanism as the elevated relaunch. The agent never runs the installer. The UAC prompt shows the installer's publisher when its signature verifies (not checked here). The installer file sits in the administrator-only install directory and is verified by SHA-256 at build time (`scripts/ci/Build-Windows.ps1` `PawnIoPayload`), not again at launch. The app only offers the action when the agent's reason string says PawnIO is the only thing missing, so it is never offered in a virtual machine.

**Installer side.** The NSIS installer always copies the payload and runs the PawnIO installer only when the user ticked the checkbox or passed `/CPUTEMP=1`, and PawnIO's service key is absent. In-app updates (`/S /UPDATE` as SYSTEM) never pass it. Exit codes 0 and 3010 count as success; other codes are logged and the install continues; no reboot is triggered. Uninstalling Arcane Uplink removes only its copy of the payload, never PawnIO.

**Residual risk, accepted with the opt-in.**

- PawnIO's code and its signing key are outside this project's control. Its earlier signing certificate was blocked by an anti-cheat vendor (reported fixed in 2.1.0); whether current Defender, Smart App Control or anti-cheat products flag 2.2.0 is not verified
- The agent holds the device handle while it runs, so uninstalling PawnIO while the service runs may need a restart
- The licence exception covers programs that talk to PawnIO only through its IOCTL interface, which is all the agent does; redistributing the unmodified installer is GPL redistribution, handled by `packaging/windows/pawnio/NOTICE.txt` (licence texts and source links; the complete source archives are attached to each release)

Tests: `resources::windows::cpu_die_temp::tests` (decoding, IOCTL codes, module pinning, VM and signing refusal, retry state machine), `resources::windows::sampler::tests::missing_pawnio_is_appended_to_the_reason_only_when_flagged`, `the_unprivileged_fallback_never_builds_the_pawnio_source`; `platform::elevation::tests` (`ElevatedLaunch`, `wait`); `features::resources::live::temperatures::tests` (enable action visibility, exit codes). Not verified live: no driver was installed or loaded and no installer was run while writing this section.

## System journal read access (Linux, 2026-12-08)

The agent unit (`crates/uplink-agent/dist/linux/arcane-uplink-agent.service`) sets `SupplementaryGroups=systemd-journal`, so the `arcane-uplink` account can read the whole system journal: every unit, process and user, including messages that may carry hostnames, paths, usernames or tokens printed by other software. Without the group `journalctl` returns only the account's own, usually empty, user journal, and the Software > Reliability collector reports "The journal is not readable by the service account". The group is created by systemd itself. This adds boundary B16. It is not a capability and does not widen the unit's hardening (`NoNewPrivileges`, `ProtectSystem=strict`, the capability bounding set and the syscall filter are unchanged).

**Why.** The collector records crashes (systemd-coredump), failed units, systemd-oomd and kernel OOM kills, kernel oops/panic lines and unexpected shutdowns. All of them exist only in the journal.

**What the agent does** (`crates/uplink-collectors/src/installs/linux/reliability/`):

- Reads only through `journalctl -o json --no-pager`, run by `SystemCommandRunner` with fixed arguments. No IPC command, setting or caller-supplied value reaches the arguments; the only variable is the agent's own last-read cursor or `--since=-30d` on the first read
- `JournalReliability` asks for four systemd `MESSAGE_ID`s (coredump, unit failure, process exit, oomd kill) and kernel-transport messages of priority 0 to 4 (`MATCHES`), at most 2000 entries per poll. `JournalBoots` reads `journalctl --list-boots` and, per previous boot, the last 10 entries (`-n 10 --reverse`), a stop/shutdown marker lookup and the kernel priority 0 to 4 lines of that boot. Entries outside these filters are not requested, except the last 10 of a boot, which are used only for their timestamps (`judge`)
- Stores per event only the extracted fields: kind, app name, executable path and package version for crashes, the `MESSAGE` text of unit failure, oomd and kernel OOM/fault records (first line only for crashes, with the rest kept as `Stack trace`), unit name, result, exit code and status, signal, killed process name, pid and uid, boot id and timestamps. Raw journal entries are never persisted or forwarded; entries that match no tracked kind are dropped in `classify`. Core files are never read
- Stored events are returned to `Read`-tier IPC callers as the installs `Reliability` payload, so those fields (including a crashed executable's path and a kernel or unit message) are as visible as the rest of the installs data

**Residual risk, accepted.**

- A compromise of the agent account now also reads the entire journal, not only the records the collector keeps. The account already holds `CAP_BPF`, `CAP_PERFMON`, `CAP_NET_RAW` and `CAP_NET_ADMIN` and can read the monitoring database, so the journal is added disclosure, not escalation; the group grants no write access and no `journalctl --rotate` or `--vacuum` right (those need root)
- Content written by other software into a matched record (a unit failure or kernel message, a crash stack trace) is stored and shown verbatim, so a secret printed in one of those lines is persisted in the database and readable at `Read` tier. Not redacted

Tests: `installs::linux::reliability::journal::tests` and `boots::tests` (classification, match terms cover every tracked message id, `a_volatile_journal_is_unavailable_and_reports_nothing`, `an_unreadable_journal_is_unavailable`) run against recorded `journalctl` fixtures. Not verified live: no service was installed and no `journalctl` was run as the service account while writing this section.

## Entity actions (Act tier)

The `actions` pillar (`crates/uplink-proto/src/actions.rs`) is the first `Act`-tier surface. It ends processes, stops, starts or restarts services, deletes paths permanently, finds what holds a file open, force deletes, measures folders the caller cannot read and (Linux) lists deleted-but-open files. This adds boundary B17. Entity actions are not `uplink_core::action::Action` variants and no alert rule can reach them.

**Tier rule.** `dispatch::ACT_PILLARS` holds only `actions`. An `Act`-declared request for any other pillar, and every `Act` subscription, is still refused before lookup or decoding (`tests/act_tier_surface.rs`). For `actions` the dispatcher decodes the body, derives the tier (a `Read` label on an `Act` body is `TierMismatch`) and calls `Authorizer::authorize_act(peer, class)`:

- Windows: `WindowsAuthorizer::granted_tier` is unchanged - only SYSTEM or an elevated administrator token reaches `Act`, for both classes. An unelevated app gets `Act` per action through the per-action UAC helper (B19), whose own elevated token is what the agent checks; an elevated app sends `Act` itself. `ActionsService` re-checks the tier from the peer's token (`TierGate`) before anything else
- Linux: `Change` commands need polkit `dev.arcaneuplink.act`, `Inspect` commands `dev.arcaneuplink.inspect`, both `auth_admin_keep` (decision D21), evaluated against the pinned (pid, start-time) subject; socket admission still limits callers to root, the agent account and the socket group
- `CancelJob` and `CancelWatchedJob` are `ConsentClass::LocalSetting`; reading capabilities, a job or a watched job is `Read`

**Safety policy.** `uplink_core::entity_policy` decides every deleted path and every stopped service in the request (`ActionPolicy::check_request`): `Denied` fails `Protected`, `Warn` without `acknowledge_warning` fails `NeedsAcknowledgement`. Inspected paths only need a valid absolute shape. Executors must pass every resolved target (final path after reparse resolution, live process facts) through the `TargetGuard` in `ExecRequest`, so the decision never rests on client input alone.

**Jobs.** Every `Act` runs as a job owned by the caller's account (SID or uid). At most 4 jobs run per machine and 1 `Change` job per account. `Read(Job)` and `CancelJob` for a foreign, unknown or expired id get one indistinguishable answer. Job ids are 128-bit random. Agent shutdown cancels every running job and audits it.

**Watch tokens.** A token lets a process other than the submitter follow and cancel the one job submitted with it; it never starts anything, because it is accepted only inside an `Act` request, which already needs `Act`. The agent keeps only `sha256(token)`, looks jobs up by that hash, binds a token to at most one job (a second `Act` with it is `BadRequest` and runs nothing - the single-use guarantee for an approved UAC request) and forgets the binding 10 minutes after the job ends. An unknown token reads as "not submitted yet". Refusals after a successful decode are stored as `Failed` jobs so the token holder can read the reason.

**Audit.** Every executed job writes `actions_log` rows (`rule_id` NULL, `action_kind` `entity.*`): a `started` row before a `Change` job runs, so a crash mid-delete leaves a trace, and a `finished` row with the outcome. The context records the caller's SID or uid, pid, resolved account name and elevation, on Windows the peer image resolved by the agent (`QueryFullProcessImageNameW`) and whether it is the agent's own executable, the declared origin and `requested_by` (recorded, never trusted), up to 50 targets of at most 4 KiB each, the acknowledgement and counts. The alerts `ActionsLog` read returns `notify` rows only, so these rows are not exposed through it; the local REST API has no route to the pillar. Each finished job also raises an `entity_action` event naming the target by process, service or leaf file name only.

**Limits.** 256 paths per request, 64 processes and 64 services per force delete, 4096-byte paths and 512-byte names, measure depth 1-3 and at most 200 top files.

**Residual risk, accepted.**

- An elevated administrator (or root, or a polkit-authorised user on Linux) can use the agent to end any non-critical process, stop any non-critical service and delete any path the policy does not protect - equivalent to what that account can already do itself. The policy protects the system, not user data
- On Linux, `auth_admin_keep` lets the same session repeat actions of the same class without a new prompt for a few minutes
- A watch token is a bearer capability: a process that reads it can follow and cancel that one job
- Executors must route every resolved target through `TargetGuard`

**Windows executor.** `WindowsEntityExecutor` (`crates/uplink-agent/src/actions/windows/`) performs every action inside the agent as LocalSystem. Processes are opened once by pid, matched on their creation time and ended on that handle after the process policy ran on the live facts (`IsProcessCritical`, image path, the agent itself, the requesting app). Services go through the Service Control Manager with per-call rights; the policy runs on the service and on every running dependent before any control call, and a stop with running dependents fails unless the user included them. Deletes open each path from the drive root with handle-relative opens that never follow a link (`SafeRoot`), re-run the path policy on the verified path and delete without following links; drives the service cannot see or that are network drives are refused, because SYSTEM has none of the user's network credentials. A force delete looks the holders up again and refuses the whole job (`TargetChanged`) if any process it was told to end is not a current holder with the same start time, or any service it was told to stop does not run in a holder; nothing is ended before every choice passed this check and the policy. Residual risks:

- SYSTEM deletes whatever an elevated administrator asks for within the policy, including other users' files; the policy protects the system, not user data
- Restart Manager does not see every holder (folders only browsed, some kernel and antivirus handles, processes it cannot query), so a force delete can still leave items in use; the lookup's limits reach the user verbatim in `LockHolderReport.limits` and no undocumented handle scan is used
- Removal at restart writes `PendingFileRenameOperations` under `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager`, processed by the Session Manager early in the next start-up. The items keep using space until then and a program that recreates them first keeps them. `ScheduledAtRestart` counts what will be removed then and is never reported as deleted

Tests: `actions::windows::tests` (dependents ordering, restart, timeout, disabled, policy before control, process identity and policy, hosted services, holder re-verification, services not run by a holder, what is scheduled at restart; live: ending the test's own child process, the system folder refusal, delete, measure and lock holders in a scratch folder), `actions::windows::errors::tests`, `actions::windows::scm::tests`. Not verified live: no service was stopped or started and no removal at restart was registered while writing this section.

**Linux operations.** `LinuxEntityExecutor` forwards every action to the root action helper (B18); the helper performs them (`crates/uplink-agent/src/act_helper/ops/`). Limits:

- Only system `.service` units can be stopped, started or restarted; user units, sockets, timers and other unit types are refused. The name is checked by the policy as sent and again as the canonical unit id systemd resolves it to, so an alias cannot reach a protected unit. A stop or restart also stops the active units that `Requires=` or `BindsTo=` it (systemd's own propagation, at most 64 units examined); they are listed and must be included explicitly, and each service among them passes the policy. systemd's own refusals (`RefuseManualStop=`, masked units) reach the user with systemd's text
- Paths on network file systems (`nfs`, `nfs4`, `cifs`, `smb3`, `fuse.sshfs`, `9p`, `ceph`, `glusterfs`) are not deleted: root squashing and per-user share credentials make results as root unpredictable. Deletes never follow a link anywhere on the path and stay on the target's own mount
- Unlinking a file a process holds open succeeds on Linux, but its space is freed only when the last holder closes it. A force delete looks for such files afterwards and reports how many are still open; nothing is scheduled for removal at restart
- Ending a process that belongs to a service whose unit restarts it only restarts it; a graceful end that does not finish within 5 s says so and names the unit

Tests: `actions::tests` (limits, protected paths never reach the executor, acknowledgement, resolved-process recheck, quick and slow jobs, foreign ids, cancel, `Busy`, shutdown, watch tokens, refusals readable by token, tier re-check), `actions::jobs::tests`, `actions::policy::tests`, `actions::audit::tests` (capped context, `entity_rows_never_reach_the_alerts_actions_log`), `authz::tests::linux_act_uses_the_class_action_and_windows_needs_elevation`, `act_class_of_a_request_fails_closed_to_change`, `tests/act_tier_surface.rs` (`actions_pillar` module), `runtime::read_source::tests::entity_actions_are_not_exposed`, `uplink-host` `fallback::tests::entity_actions_need_the_agent`, `packaging/linux/tests/polkit-rules.test.mjs`. Not verified live: no action was performed and no polkit prompt was shown while writing this section.

## Root action helper (Linux)

The Linux agent runs as `arcane-uplink` without the rights to end other users' processes, delete their files or control services. Entity actions (B17) go to a root helper started by systemd per connection (decision D20): `arcane-uplink-act.socket` (`Accept=yes`, at most 4 connections) spawns one `arcane-uplink-act@.service` instance running `uplink-agent act-helper` with the connection as stdin and stdout; it serves one request and exits. Socket activation was chosen over a polkit `.rules` grant so it works on polkit 0.105 (Ubuntu 22.04) and adds no rule letting the agent account start root units. This adds boundary B18.

**Who can connect.** The socket is `/run/arcane-uplink-act.sock`, mode 0600, owned by `arcane-uplink`, directly in root-owned `/run`, so no other account can connect or replace it. The helper reads `SO_PEERCRED` and exits without reading a byte unless the peer is that account. The agent refuses a socket not served by root.

**What the helper re-checks, in order.** One request line of at most 64 KiB within 10 s, protocol version 1, unknown top-level fields refused (`act_helper::protocol`); limits and the safety policy on the request (`ActionPolicy::check_request`, the same code the agent runs); the subject - the app process the agent saw on its own socket, by pid, `/proc` start time and effective uid - must still exist unchanged; polkit `CheckAuthorization` for that subject with `dev.arcaneuplink.act` (`Change`) or `dev.arcaneuplink.inspect` (`Inspect`), user interaction allowed, asked by the helper as root; the subject again (polkit may have waited); then the operation, which passes every resolved target (canonical unit id, path opened without following links, live process) through the `TargetGuard`. Any later line other than `Cancel`, a second request included, cancels the job; so does the agent hanging up. Progress is sent at most 10 times a second. One journal line per request records the job, the caller and subject uids, the command kind and the outcome (`journalctl -u 'arcane-uplink-act@*'`).

**polkit owner annotation.** polkit lets only root, or an account named in an action's `org.freedesktop.policykit.owner` annotation, ask about a subject that runs as another user (polkit(8); `may_identity_check_authorization` in polkit's interactive authority). `dev.arcaneuplink.act` and `dev.arcaneuplink.inspect` name `unix-user:arcane-uplink`, so the agent's own check (B17) can reach the app's process at all; the helper needs no annotation as root. `dev.arcaneuplink.configure` and `dev.arcaneuplink.configure-egress` carry no annotation, so the agent's checks for them fail closed for any caller that is not the agent account or root.

**Hardening.** Root with `CapabilityBoundingSet=CAP_KILL CAP_DAC_OVERRIDE CAP_DAC_READ_SEARCH CAP_FOWNER CAP_SYS_PTRACE`, `NoNewPrivileges`, `ProtectSystem=full` (`/usr`, `/boot`, `/efi`, `/etc` read-only behind the policy's own deny list), kernel tunables, modules, logs, cgroups, clock and hostname protected, namespaces, realtime and set-uid restricted, `MemoryDenyWriteExecute`, native syscalls only from `@system-service` (which includes `pidfd_open` and `pidfd_send_signal` on systemd 249 and 257), `AF_UNIX` only with a private network namespace (the system bus is a path socket and stays reachable), `RuntimeMaxSec=1h`, idle I/O priority. `ProtectHome` and `PrivateTmp` stay off on purpose: user files in `/home` and the real `/tmp` are what the actions delete and measure.

**Opting out.** `systemctl mask --now arcane-uplink-act.socket`; the maintainer scripts leave a masked socket alone, so the mask survives upgrades. The agent then reports every action `Unavailable`, as it does in the AppImage, which ships no units.

**Residual risk, accepted.**

- A compromised agent account can make the helper ask polkit for any subject process it can name, which raises an authentication prompt in that user's session; nothing runs unless someone authenticates
- With `auth_admin_keep` a kept authorisation is reused for about five minutes. Current polkit (read from `polkitbackendinteractiveauthority.c` on the main branch) stores and matches it per `unix-process` subject - pid, start time and uid - not per session, so within that window a compromised agent account can have the helper act again for the same still-running app process, within the safety policy, without a new prompt. Whether polkit 0.105 (Ubuntu 22.04) matches the same way is not verified
- The helper acts with root's reach inside the policy: it ends any non-critical process and deletes any unprotected path, including other users' files, for a user who authenticated as an administrator
- A folder is measured by path after it was opened without following links, so a link swapped in between could redirect a measurement (read-only; deletes are handle-relative and not affected)

Tests: `act_helper::protocol::tests` (oversize, unknown fields, other versions, a second request, cancel-safe line reads), `act_helper::tests` (a peer that is not the agent account is refused before any read, a polkit refusal or error runs nothing, a changed subject is refused before polkit, protected paths never reach the operation, progress then exactly one result, `Cancel`, EOF and a second request cancel a long operation), `act_helper::auth::tests`, `act_helper::shipped` (socket owner and mode, sandbox and capability set, both units in the deb, rpm and tarball, the owner annotation), `act_helper::ops::*::tests`, `actions::linux::tests` (no socket means `Unavailable` and the reinstall message, progress relayed, cancel sent and the connection dropped after the grace), `packaging/linux/verify-units.sh` (`systemd-analyze verify` of both units, the socket's enabled state across install, upgrade and remove in `scriptlet-upgrade-test.sh`). Not verified live: no request reached a running helper, no polkit prompt was shown and the kept-authorisation matching was not observed on a real polkit while writing this section.

## Per-action UAC helper (Windows)

An unelevated Windows app gets `Act` for one action at a time through a short-lived elevated child (decision D19): the app writes a request, Windows starts `uplink-agent.exe elevated-action --request <path> --digest <sha256>` through a UAC prompt, and the helper submits one `actions` `Act` to the agent with its own elevated token and exits. It is an IPC client, not an executor: the agent re-authorises the token (B17), re-checks the policy on resolved targets, runs, audits and tracks the job, and the app follows it with the watch token it minted. This adds boundary B19.

**What it reuses from B13.** The request-passing shape reviewed for the removed consent helper: a single-use CSPRNG-named file (`arcane-uplink-elevated-<32 hex>.json`), its sha256 on the elevated child's command line, a 120 s freshness window (5 s future skew), a name-shape check on `--request` before any filesystem call, exit codes as the only result channel and a logfmt audit line written only into a trusted log directory (`secure_dir::is_trusted_directory`), with control characters, U+2028 and U+2029 stripped and every value quoted.

**What differs.**

- **Request folder.** `<SystemRoot>\Temp`, with `SystemRoot` read from `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion` (never the environment), written with `create_new`. Any administrator account can read it, which a standard user needs when an administrator answers the prompt; other standard users cannot open it. Same-user tampering is defeated by the digest, not the folder
- **The elevated side never writes or deletes there.** The helper opens the file read-only with `FILE_FLAG_OPEN_REPARSE_POINT`, refuses a reparse point, a folder or more than 64 KiB and reads it once. The app deletes its own file on every path (drop of `ElevatedRequestFile`)
- **Validation order, all inside the elevated process and fail closed:** token elevated (else exit 10); exactly `--request` and `--digest`; digest 64 lowercase hex; path an absolute drive-letter path with backslashes only, no `\\?\`, UNC, device, stream, `.`, `..` or empty component and the exact leaf shape; digest match; envelope with unknown top-level fields refused, `version` 1, `kind` `action`, freshness (old requests exit 16); body decoded with the agent's own types (unknown command fields are dropped and the typed value is re-encoded); declared SID shape and watch-token shape; allow-list by exhaustive `match` (`KillProcess` with `Force`, `ControlService`, `DeletePaths`, `FindLockHolders`, `ForceDelete`, `MeasureTree`; `ListDeletedOpenFiles` and `Graceful` refused); limits and the safety policy on every deleted path and stopped service (`ActionPolicy::check_request` with the registry-derived `HostPathEnv`). Only then does it connect, to the platform pipe only, trusting only a SYSTEM or administrator server
- **Single use.** The watch token in the request binds at most one job in the agent, so replaying the approved request (or racing a second helper with it) runs nothing
- **Lifetime.** No listening pipe, socket or port; the agent gets 25 s to answer and a watchdog ends the process with exit 14 at 30 s. The app stops waiting after 60 s
- **Exit codes** (`uplink_proto::elevated::HelperExit`, shared by both sides): 0 submitted, 10 not elevated, 11 refused, 12 service unreachable, 13 service refused, 14 failed, 15 unsupported platform, 16 expired; 17-19 reserved for the elevated scan
- **Audit** (`uplink-elevated.log` in the agent log directory): time, pid, subcommand, outcome and reason, exit code, declared SID, the helper's own SID, command kind, target count, job id. Never paths or file names. The authoritative record is the agent's `actions_log` row and `entity_action` event with origin `uac_helper`; the event's approval reads `uac_prompt` only when the agent resolved the peer image to its own executable

**Residual risk, accepted.**

- Malware in the user's session can raise the same prompt at a moment of its choosing, with a request it wrote; the prompt is the only consent point and the policy still applies
- No code signing (decision D29): the prompt names `uplink-agent.exe` with "Unknown publisher", which users are trained to click through
- A watch token lets same-user processes that read it follow and cancel that one job
- `requested_by` is the app's unverified statement; it is recorded, never used for a decision
- A standard user answering with an administrator's credentials runs the helper as that administrator; the job is owned by the administrator's account, and the app follows it only through the watch token

Tests: `elevated::action::tests` (every argument and path form refused before the filesystem with a reader that panics, digest mismatch, malformed envelopes, expiry, allow-list, limits and policy refusals never reaching the agent, the submitted request's token and origin, unknown command fields dropped, exit-code mapping, an agent that never answers, no path in any audit line; on Windows the request file is byte-identical after every outcome and the reader refuses folders and oversize files), `elevated::audit::tests`, `cli::tests::elevated_action_passes_its_arguments_through_unchecked`, `elevated_consent_is_an_unknown_command`, `uplink_proto::elevated::tests`, app `platform::elevated_request::tests` and `entity::elevated::tests`. Not verified live: no UAC prompt was shown, no helper ran elevated and no action was submitted while writing this section.

## Elevated MFT scan helper (Windows)

The Storage tab's fast scan reads an internal NTFS volume's Master File Table directly. An elevated app reads it in-process; an unelevated app gets one UAC prompt per scan for `uplink-agent.exe elevated-scan --request <path> --digest <sha256>`, which parses the table elevated and streams the facts to the app over a single-use pipe. The app builds the tree itself. This adds boundary B20.

**What the elevated process does.** The B19 request checks (elevated token, argument and path shape, digest, version, freshness) with `kind` `volume_scan`; the body's exact shapes (`\\.\pipe\arcane-uplink-scan-<32 lowercase hex>`, `\\?\Volume{GUID}\`, non-zero app pid) before any pipe or volume is opened; the volume's eligibility again inside `NtfsVolume::open` (NTFS, fixed, not USB). It runs the MFT parser (`uplink_osops::scan::ntfs`, no `unsafe` in the parsing modules) over the raw volume, then streams length-prefixed MessagePack frames (`ScanFrame`: progress, fact batches, done or failed) and exits 0, 17 (not eligible, with the reason sent when the pipe was reachable), 18 (pipe check failed) or 19 (read failed). It never reads from the pipe, so nothing the app sends after the approval reaches the elevated process. A failed write is the cancel signal. A watchdog ends it shortly after 10 minutes.

**Pipe squatting and impersonation.** The app creates the pipe before it writes the request, with `FILE_FLAG_FIRST_PIPE_INSTANCE`, one instance, `PIPE_REJECT_REMOTE_CLIENTS` and a DACL granting only `FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE` (`SCAN_PIPE_CLIENT_ACCESS`) to the signed-in user and Administrators (an over-the-shoulder administrator runs the helper as another account); nobody gets `FILE_CREATE_PIPE_INSTANCE`, and the helper asks for exactly those rights. The pipe name is covered by the approved digest. The helper opens it with `SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION`, so a server, genuine or squatting, can identify the elevated token but never impersonate it, and refuses (exit 18) unless `GetNamedPipeServerProcessId` is the declared app pid. The app accepts one client and drops the pipe unless `GetNamedPipeClientProcessId` is the helper it started.

**Untrusted input in the app.** Every frame length is checked against 1 MiB plus framing before anything is allocated; batches are re-validated (at most 4,096 facts, names of 1-255 UTF-16 units without `\`, `/` or NUL) and a scan may send at most 64 M facts. Any violation abandons the fast scan for the walker with "The fast scan sent data Arcane Uplink could not read". A non-zero exit after `Done` discards the tree.

**Residual risk, accepted.**

- The parser runs elevated over on-disk data. It is limited to internal NTFS volumes; crafting such a volume's file table already needs raw write access to the disk, which is an administrator's
- One approval shows the signed-in user every user's file names, folder structure and sizes on that volume. Never resident file contents (the facts carry names, sizes, flags and record references only), and the result is never saved (`ScanReport::elevated`)
- The audit is the helper's line in `uplink-elevated.log` only (volume GUID path, requested-by SID, elevated account, records, corrupt, torn, outcome, exit code; never a file name). The agent service is not involved, so no `actions_log` row or event is written
- Malware in the user's session can raise the same prompt; the prompt is the consent point, as for B19

Tests: `uplink-osops` `scan::ntfs::frame::tests` (oversized lengths refused before allocation, truncation, garbage, bad names, round trip equals direct feeding), `uplink-proto` `elevated::tests::scan_bodies_accept_only_the_exact_shapes` and the exit code table, agent `elevated::scan::tests` (malformed bodies refused before any pipe or volume with openers that panic, identification-level open flags, server pid mismatch, not eligible, read failure, cancelled write, audit counts without names, the live pipe client streaming into an in-process pipe server), `elevated::audit::tests::scan_counts_follow_the_action_fields`, app `features::resources::storage::fast_scan::tests` (eligibility table, exit code reasons, a client that is not the helper, a failing exit after `Done`, a cancelled prompt, cancel within 2 s, the real pipe server fed by this process). Not verified live: no UAC prompt was shown and no volume was read raw while writing this section.
