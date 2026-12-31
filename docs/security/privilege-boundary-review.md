# Privilege boundary security review

Static review of `uplink-agent` as a local privilege-escalation and abuse target, plus the IPC
surface, privileged operations, data paths, untrusted input handling and supply chain around it.
Initial review 2026-09-15, extended with each boundary added since (latest 2026-12-29). Method: source review plus targeted `cargo test` and greps. No elevated
operation was performed (no service install, no driver load, no live polkit prompt).

Audience: maintainers and contributors who change code across a privilege boundary. Every finding
carries a severity, whether it is reachable by an unelevated local user or only by a local
administrator, a pointer into the source and the fix or the reason it is accepted. Pointers use
paths and symbol names; line numbers drift, so treat a `:line` suffix as a hint and search for the
symbol. Dated sections record when a decision was made.

The desktop UI is the iced app (`crates/uplink-app` over `crates/uplink-host`). An earlier webview
host (`ui/src-tauri` and a React frontend) no longer exists; the findings that mention it (F5, F6
and M4) describe what was reviewed at the time. Where a boundary changed,
the section carries a status line.

Reading order: [Trust boundaries](#trust-boundaries) is the index (B1 to B23), [Findings](#findings)
holds the numbered findings with their status, [Known limitations](#known-limitations) lists what
is open and why, and the per-feature sections after "Verified clean" cover boundaries added later
(updates, GeoIP, PawnIO, journal access, entity actions, the Linux root helpers, the two
Windows elevated helpers and the Flatpak app). To report a vulnerability, see [README.md](README.md).

## Trust boundaries

| # | Boundary | Who is on the low side | Enforced by | State |
|---|---|---|---|---|
| B1 | UI process -> agent (Windows named pipe `\\.\pipe\arcane-uplink`) | any interactive local user | pipe DACL + `PIPE_REJECT_REMOTE_CLIENTS` + token impersonation (`crates/uplink-proto/src/transport/windows.rs:175`, `crates/uplink-proto/src/transport/policy.rs:47`) | holds |
| B2 | UI process -> agent (Unix socket `/run/arcane-uplink/agent.sock`) | members of group `arcane-uplink` | socket mode 0660 + `SO_PEERCRED` + start-time pinning (`crates/uplink-proto/src/transport/unix.rs:85`, `:131`) | holds |
| B3 | Request tier -> privileged operation | any admitted client | authorisation middleware before dispatch (`crates/uplink-agent/src/dispatch.rs:241`) | holds; on Windows every `Configure` command also passes a three-class consent gate - `Privileged` needs elevation, `Egress` an interactive user - see F4 |
| B4 | Agent -> outside world (notifier HTTP, SMTP, probes) | any `Configure`-tier caller; on Windows any interactive local user with no elevation | shared egress guard (`crates/uplink-core/src/net_guard/`), probe volume bounds (`reachability/common/limits.rs`), and a consent gate refusing non-interactive and unidentified callers (`reachability/consent.rs`) | F2, F3 fixed; F4 decided (residual accepted) |
| B5 | Agent secrets -> any reader | any `Read`-tier caller, any local user with DB read access | keyring / 0600 file + write-only IPC contract (`crates/uplink-proto/src/alerts.rs:10`) | holds; error strings are URL- and token-free, see F1; internal entries are reserved from channel ids, see M1 |
| B6 | Agent data dir / logs -> other local users | any local user (Windows), group members (Linux) | directory ACL/mode (`crates/uplink-agent/src/secure_dir.rs:32`) | restricted to SYSTEM/Administrators (Windows) and `0700` (Unix); packaging lags, see M1 |
| B7 | Agent binary/bytecode integrity | local administrator / service manager | embedded eBPF object, quoted service ImagePath | holds except the eBPF env override, see M2 |
| B8 | UI decisions -> agent | the UI process, unprivileged unless the user relaunched it elevated on Windows | agent re-derives tier and re-authorises every request | holds, see "Verified clean"; an elevated UI passes the `Privileged` class, see "Elevated desktop app" |
| B9 | Agent -> release host (manifest + package download) | the release server and the network path; no IPC caller chooses the destination | compile-time `MANIFEST_URL`, HTTPS only, asset URL must equal `<RELEASE_BASE_URL>v<V>/downloads/<asset>` (`crates/uplink-agent/src/updates/checker.rs`) | added 2026-09-21, see "In-app updates" |
| B10 | Release package -> code the agent runs as SYSTEM / root | whoever can publish a release | sha256 + minisign against the embedded key `packaging/updater/updater.pub` (`updates/verify.rs`), signed file name must name the expected asset | added 2026-09-21, see "In-app updates" |
| B11 | Windows: verified package -> SYSTEM-launched NSIS installer -> relaunched UI per session | any interactive user (may request the install) | SYSTEM/Administrators-only staging dir, locked handle + re-hash before launch, UI relaunch only as the recorded session's own user (`updates/install_windows.rs`, `updates/relaunch_windows.rs`) | added 2026-09-21, see "In-app updates" |
| B12 | Linux: agent account -> root update helper | the `arcane-uplink` service account | polkit rule scoped to start of one unit, helper re-verifies everything it installs (`updates/install_linux.rs`, `dist/linux/50-arcane-uplink.rules`) | added 2026-09-21; fails closed on Ubuntu 22.04, see "In-app updates" |
| B13 (removed) | Windows: unelevated app -> elevated consent helper (`uplink-agent elevated-consent`) | any process running as the interactive user | a fixed allow-list, the sha256 of the approved request pinned on the elevated child's command line, a 120 s freshness window, an elevation self-check and a name-shape check on the `--request` argument, all inside the elevated process (the deleted `crates/uplink-agent/src/consent/`) | added 2026-09-26, removed 2026-12-02; historical, see "Removed: elevated consent helper" |
| B14 | Agent -> GeoIP host (DB-IP Lite database download) | the DB-IP server and the network path; an IPC caller chooses only whether and when, never the destination | compile-time `https://download.db-ip.com/free/` URL, HTTPS only, 256 MiB download cap, mmdb open + test lookup before install (`crates/uplink-enrich/src/updater.rs`, `crates/uplink-agent/src/runtime/geoip_provisioner.rs`) | added 2026-12-03; no checksum, see M3 and "GeoIP database downloads" |
| B15 | Windows: agent (SYSTEM) -> PawnIO kernel driver; unelevated app -> elevated PawnIO installer | the agent's own sampler thread only (no IPC command reaches it); the interactive user for the installer, through a UAC prompt | device ACL `D:P(A;;GA;;;SY)(A;;GA;;;BA)` from PawnIO's INF, `Privileged`-mode-only construction, module blobs pinned by SHA-256 before load, refusal under test signing or kernel debugging (`crates/uplink-collectors/src/resources/windows/cpu_die_temp.rs`); installer in the administrator-only install directory, launched with `runas` (`crates/uplink-app/src/platform/elevation.rs` `Elevation::run_elevated`) | added 2026-12-08, see "CPU package temperature through PawnIO" |
| B16 | Linux: system journal -> agent account (group `systemd-journal`) | any unit, process or user that writes to the journal; the agent only reads | `SupplementaryGroups=systemd-journal` in the unit, `journalctl` read-only with fixed match terms, only the fields of the five Reliability record kinds kept (`crates/uplink-collectors/src/installs/linux/reliability/`) | added 2026-12-08, see "System journal read access (Linux, 2026-12-08)" |
| B17 | App -> agent `Act` (`actions` pillar: end processes, control services, delete, inspect) | on Windows only SYSTEM or an elevated administrator token; on Linux any admitted caller who passes polkit `dev.arcaneuplink.act` or `dev.arcaneuplink.inspect` (`auth_admin_keep`) | `dispatch::ACT_PILLARS` allow-list, `Authorizer::authorize_act`, tier re-check in the service, entity safety policy on the request and on resolved targets, caller-owned jobs, single-use watch tokens, `actions_log` audit and `entity_action` events (`crates/uplink-agent/src/actions/`) | added 2026-12-13, see "Entity actions (Act tier)" |
| B18 | Linux: agent account -> root action helper (`uplink-agent act-helper`) | the `arcane-uplink` service account only | socket `/run/arcane-uplink-act.sock` mode 0600 owned by the account, `SO_PEERCRED` re-check, one bounded request, safety policy on the request and on resolved targets, the app's process re-verified and re-authorised with polkit by the helper as root, systemd sandbox with five capabilities (`crates/uplink-agent/src/act_helper/`, `dist/linux/arcane-uplink-act.socket`, `dist/linux/arcane-uplink-act@.service`) | added 2026-12-13, see "Root action helper (Linux)" |
| B19 | Windows: unelevated app -> per-action UAC helper (`uplink-agent elevated-action`) | any process running as the interactive user can write a request and raise the prompt; only an approved prompt starts the helper | path shape before any filesystem call, sha256 of the approved bytes pinned on the command line, 120 s freshness, exhaustive command allow-list, limits and safety policy inside the elevated process, single use through the agent's watch-token binding, no listener, 30 s watchdog (`crates/uplink-agent/src/elevated/`, `crates/uplink-app/src/platform/elevated_request.rs`) | added 2026-12-13, see "Per-action UAC helper (Windows)" |
| B20 | Windows: unelevated app -> elevated MFT scan helper (`uplink-agent elevated-scan`) | any process running as the interactive user can write a scan request and raise the prompt; only an approved prompt starts the helper, which then reads one internal NTFS volume raw | the B19 request checks with `kind` `volume_scan`, exact pipe name, volume GUID path and app pid shapes before any pipe or volume is opened, eligibility re-checked inside the elevated process, output-only pipe created first by the app (first instance, local clients only, DACL for the user and Administrators), both pid checks, identification-level SQOS on the helper side, untrusted-input frame reader in the app, 10 minute lifetime (`crates/uplink-agent/src/elevated/scan.rs`, `crates/uplink-osops/src/scan/ntfs/frame.rs`, `crates/uplink-app/src/features/resources/storage/fast_scan.rs`) | added 2026-12-13, see "Elevated MFT scan helper (Windows)" |
| B21 | Linux: whatever serves the agent socket -> app in a Flatpak | any program that could stand in for the agent | the ordinary server check (root or the `arcane-uplink` account); in a Flatpak also the overflow uid, only on `/run/arcane-uplink/agent.sock` in a folder that shows the same uid, gives others no access and its group no write access, and with a server and folder group that can be the agent's (`crates/uplink-proto/src/transport/policy.rs` `check_unix_server`, `crates/uplink-core/src/flatpak.rs`) | added 2026-12-29, see "Flatpak desktop app (Linux, 2026-12-29)" |
| B22 | Linux: agent account -> disk health helper (`uplink-agent smart-helper`) | the `arcane-uplink` service account only | socket `/run/arcane-uplink-smart.sock` mode 0600 owned by the account, `SO_PEERCRED` re-check, no input at all, disks found by the helper in `/sys`, only `/usr/sbin/smartctl` started, systemd sandbox with two capabilities and read-only opens of `sd` and `blkext` devices (`crates/uplink-agent/src/smart_helper/`, `crates/uplink-collectors/src/resources/linux/smart/`, `dist/linux/arcane-uplink-smart.socket`, `dist/linux/arcane-uplink-smart@.service`) | added 2026-12-29, see "Disk health helper (Linux)" |
| B23 | Linux: agent account -> disk health setup (`uplink-agent disk-setup-helper`, installs a package as root) | the `arcane-uplink` service account; through the agent an app user who passes `ConsentClass::Privileged` | polkit rule scoped to start of one unit, no input at all, constant package, units and commands, distribution and missing parts worked out by the helper, nothing removed or upgraded, a masked unit left alone (`crates/uplink-agent/src/disk_setup/`, `dist/linux/arcane-uplink-disk-setup.service`, `dist/linux/50-arcane-uplink.rules`) | added 2026-12-29, see "Disk health setup (Linux)" |
| B24 | Linux (Fedora, RHEL): `/etc/sudoers.d` -> agent account | the `arcane-uplink` service account; through events, anyone who can read them | one POSIX ACL entry `u:arcane-uplink:r-x` on the folder, no capability (`packaging/linux/agent/tmpfiles.d/arcane-uplink-sudoers.conf`) | added 2026-12-31, see "Read access to /etc/sudoers.d (Linux)" |

## Findings

| Finding | Severity | Status |
|---|---|---|
| F1 notifier errors leak secrets | high | resolved |
| F2 SSRF from the agent | high | resolved (shared `net_guard`) |
| F3 unbounded probe volume | high | resolved |
| F4 Windows `Configure` consent | high | decided; residual accepted |
| F5 service check URLs readable | high | resolved |
| F6 alert channel fields readable | high | resolved, encrypted at rest |
| M1 database and logs readable | medium | resolved |
| M2 eBPF object override | medium | resolved |
| M3 GeoIP download integrity | medium | accepted, see B14 |
| M4 webview CSP | medium | closed by removal of the webview |
| M5 secret store path | medium | open, see Known limitations |
| L1 IPC connection cap on Linux | low | open, see Known limitations |
| L2 `--log-dir` unchecked on Linux | low | open, see Known limitations |
| L3 unknown data coerced to 0 | low | open, see Known limitations |
| L4 DLL search order | low | resolved |
| L5 data-dir env in privileged mode | low | resolved |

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

Status: **resolved 2026-09-15**. `NotifierError::http` maps transport failures through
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

Status: **resolved 2026-09-15**. New `crates/uplink-agent/src/alerts/url_guard.rs`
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
Residual: the connection is not pinned to the checked address, and service checks had a parallel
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
validated, so a re-resolve cannot swap it. SMTP is pinned the same way since 2026-12-29: the notifier
opens `lettre`'s connection on the checked addresses and passes the host name only for TLS.
Mail also has rules of its own (`SmtpNotifier::check`), applied on save and before every send: a
password without TLS is refused unless every checked address is loopback; loopback is allowed, for
mail only; the local network needs the channel's `allow_private_networks`. A failure at a loopback
or local address is reported with one fixed text, so it is no oracle. 6to4, Teredo and IPv4-translated
addresses are refused for every caller, and `fec0::/10` counts as the local network.
A saved secret is bound to the server it was entered for (`ChannelKind::keeps_secret`): for mail the host (case and a final dot aside), port and user name; for ntfy and Gotify the scheme, host (same comparison) and port of the server URL, while path and topic may change. `UpsertChannel` deletes the secret before storing a configuration that changes one of them, turns mail encryption off or changes the channel type to or from mail, ntfy or Gotify, and a new channel never takes over a secret left under its id. `TestChannel` takes only a channel id, so it uses the stored settings and never an unsaved draft. HTTP channels follow no redirect (`Route::configure`), so a server cannot have a token forwarded to another host. For webhook, Discord and Slack channels the address is itself the secret, so there is nothing to bind it to. A mail channel with a user name and no password does not connect.
Per-caller differences are `GuardPolicy` values rather than weaker code paths - alert channels
use `GuardPolicy::strict` (`https` only, redirect cap 0, 5 s connect / 15 s total; a guard with a
non-zero cap is refused at `HttpSender` construction) and service checks
`GuardPolicy::service_check` (redirect cap 3, the target's own validated timeout) plus their
per-target LAN and plaintext opt-ins. Unspecified, multicast, broadcast, documentation,
benchmarking and reserved space is refused for every caller, opted in or not. Merged test suite:
`crates/uplink-core/tests/net_guard.rs`.

**Who can reach this path (2026-09-28).** `UpsertChannel` (remote kinds),
`SetChannelSecret` and `TestChannel` no longer require an elevated token on Windows; any interactive
user may run them (see F4). The guard above is therefore the bound on where a standard user can make
the agent send, and it applies to that caller unchanged:
`alerts::service::tests::an_interactive_user_manages_remote_channels_and_the_ssrf_policy_still_applies`
drives an unelevated interactive caller through `AlertsService::handle` and asserts a loopback
webhook destination is still refused with `BadRequest` and not stored. Write-only secrets (F1, F6)
and at-rest channel encryption are unchanged.

**With a proxy (2026-12-29).** Every HTTP client asks `ProxyRouter::route` instead of the second gate
alone. See "Requests through a proxy" for what the guard still promises there.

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

Status: **resolved 2026-09-15** (finishing the service-check bounds). `ProbeLimits`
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
cannot send either. What service checks already covered: `ping_interval_secs`, `timeout_ms` and the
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

**Who can reach this path (2026-09-28).** `UpsertTarget` and `RunNow` no longer require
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
read back previously configured webhook secrets. This is a deliberate tier mapping,
but the two platforms enforce materially different trust levels for identical operations.

Recommendation: decide the intended Windows policy explicitly. Either require an elevated admin
token for `Configure` (matching `auth_admin`), or keep `Configure` for interactive users but gate
the egress-capable subset (`SetChannelSecret`, `TestChannel`, `UpsertChannel`, reachability
`UpsertTarget`/`RunNow`) behind an elevation/consent check. Document whichever is chosen in the
threat model, because the current asymmetry is easy to mistake for parity.

Status: **decided 2026-09-28** (superseding the 2026-09-15 resolution).
The history matters for reading the code, so it is kept below the current model.

**Current model: three consent classes.** `Configure` still admits an interactive token on Windows
(`WindowsAuthorizer::granted_tier`). Every `Configure` command then passes `ConsentGate::check`,
which reads the command's `ConsentClass`:

| Class | Windows callers admitted | Commands |
|---|---|---|
| `LocalSetting` | any caller the tier check admitted | rules, quiet hours, acknowledge/snooze, delete channel/target, toast `UpsertChannel`/`TestChannel`, log level, updates `CheckNow`/`Install`/`SetSettings` (enabling auto-update included since 2026-12-03), agent `SetGeoipDownload`/`RefreshGeoip` (since 2026-12-03), agent `ReportConnectionLoss` (clamped, rate limited and deduplicated in `crates/uplink-agent/src/connection_loss.rs`), agent `Restart` (changes no setting, and updates `Install` already restarts the agent), resources, network and installs `SetSettings`, installs `Rescan` (they choose what the agent reads and how often, within upper bounds, and `Rescan` takes no input; decided 2026-12-25; Linux differs, see below) |
| `Egress` | an interactive token, an elevated administrator or SYSTEM; refused for a non-interactive token (service, network or batch logon) and for an unidentified caller | reachability `UpsertTarget`, `RunNow`; alerts `UpsertChannel` (remote kinds), `SetChannelSecret`, `TestChannel` (remote kinds, and an id with no stored channel) |
| `Privileged` | an elevated administrator or SYSTEM only | `SetLocalApi`, `RotateLocalApiToken`, `SetStorage`, `CompactStore` (rewrites the machine-wide database and holds history writes), `SetProxy`, `TestProxy` (see "Requests through a proxy"), `SetUpDiskHealth` (see "Disk health setup (Linux)"), events `SetWatchPaths`; **the default for any unclassified command** |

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
`UpdatesService::handle`, `ReachabilityBackend::handle` and, for every pillar registered through it
(resources, installs, network, reachability), `BackendService::handle`
(`crates/uplink-agent/src/runtime/backend_service.rs`). Values above a bound are refused with `BadRequest`, and
stored ones are clamped on load: sampling and live intervals at most 60 s, network rollup 1 h,
1,000 top processes, 256 bandwidth thresholds, 64 disabled sources and 64 AppImage folders. A caller with no peer credentials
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
than their own gate. It is deliberately stricter for installs, network and resources settings and
installs `Rescan`: `ConsentPolicy::request_class` leaves them `Privileged`, so Linux still asks an
administrator although their Windows class is `LocalSetting`. Events
`SetSettings` is `LocalSetting` here because the events pillar refuses one that changes what only
the `Privileged` `SetWatchPaths` may change (see Events settings), so on Linux only the system-file
watch and silencing System file changed need `auth_admin`.
`ConsentGate::check` keeps allowing a Unix peer, because the dispatcher's polkit check already
covered the class.
Since 2026-12-13 the defaults are no longer what grants `configure-egress`: `allow_active` does not
apply to an app started into a systemd user scope (KDE Plasma) or over SSH, which has no active
logind session, so every such write was refused. `50-arcane-uplink.rules` (polkit 0.106+, rule
`subject.isInGroup("arcane-uplink")`) and `dev.arcaneuplink.pkla` (polkit 0.105, which ignores
`.rules`; `unix-group:arcane-uplink`, `ResultAny/Inactive/Active=yes`) grant it to members of the
`arcane-uplink` group from any session. Neither grants `configure`, `act` or `inspect`. Every action
now carries the owner annotation (see "polkit owner annotation" under the root action helper),
without which the agent could not ask about the app's process at all. Tests: `authz::tests::polkit_action_follows_the_consent_class_only_for_configure`,
`linux_member_runs_local_and_egress_commands_but_privileged_needs_auth_admin`,
`linux_egress_action_still_needs_admission_and_an_identifiable_process`,
`windows_tier_check_ignores_the_class`, `request_class_matches_the_pillars_own_classification`,
`dispatch::tests::configure_commands_carry_their_consent_class_to_the_authorizer`, and
`packaging/linux/tests/polkit-rules.test.mjs` (policy defaults and action ids match the agent).

**User decision (2026-09-28, "narrow" scope).** The user asked that adding a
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
the `arcane-uplink` socket group can run the `LocalSetting` and
`Egress` commands with no prompt - including updates `Install` of the pinned, verified release,
which starts the root update helper. Linux bounds the caller set more tightly than Windows: only
root, the agent user and socket-group members are admitted at all. Since 2026-12-13 the grant
follows group membership alone, from any session: an inactive or remote (SSH) session, and any
process running as a member, is no longer refused (it was before, through `allow_active`), because
the session check also refused the app itself when started into a systemd user scope. What bounds it is not
consent but the pillars' own guards, all unchanged and all applied to an unelevated caller:
`ProbeLimits` (at most 64 targets, bounded ping count, hop count, intervals and timeouts, refused
never clamped - F3), the `net_guard` SSRF policy on every channel destination, checked on save and
before every send (F2), write-only channel secrets and fields (F1, F6) and at-rest channel
encryption. A user can also see and remove another user's targets and channels, as any
`Configure` caller always could. Not verified live: the checks were run as unit and integration
tests against synthetic peer credentials; a run against the installed service and
`cargo xtask agent --privileged` confirming no prompt or elevation message appears is pending.

**History.** On 2026-09-15 the user chose the second option above: `Configure` kept
admitting an interactive token, but the whole egress-capable subset - including `SetLocalApi` and
`RotateLocalApiToken` - required an elevated administrator (or SYSTEM) token, and anything
unclassified defaulted to `Egress`. On 2026-09-26 that elevation became obtainable in the
moment through a short-lived elevated helper (see "Removed: elevated consent helper"), for
reachability `UpsertTarget` only. On 2026-09-28 `TestChannel` was refined by the stored
channel's kind, because it carries only a channel id: `AlertsService::handle` looks up the *stored*
channel before the consent check and reuses `ConsentPolicy::channel_class`, so a desktop-toast
test-send is a `LocalSetting`; an id with no stored channel is never passed to `channel_class` and
stays `Egress` (fail closed). That refinement is kept. The helper's only use, `UpsertTarget`, moved to the `Egress` class that any
interactive user may run, which left its allow-list empty; the helper was later deleted.

### F5 (high, unelevated) Service check URLs are returned in full to any `Read`-tier caller

Found 2026-09-15, and fixed afterwards. `ReadCommand::Targets` and `ReadCommand::Target`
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

Status: **resolved 2026-09-16**. Decision: the check URL is treated like a channel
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

The check form shows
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

Found 2026-09-16 by the F5 neighbour audit, and fixed afterwards. `ReadCommand::Channels` built each
`ChannelView` from the stored `ChannelConfig` cloned verbatim (`crates/uplink-agent/src/alerts/service.rs:199`
at `0a5168b`), so every admitted IPC client received the ntfy `topic`, the full ntfy and Gotify
`server_url` and the SMTP `username`. On a public ntfy server the topic name is the only access
control: anyone who learns it can subscribe to or publish on the channel. A server URL can carry a
reverse-proxy capability in its path or credentials in its userinfo, and an SMTP username is half of
the credential pair (an API key id on several providers). Same class as F1 and F5. The keyring
secrets themselves (webhook/Discord/Slack URL, ntfy/Gotify token, SMTP password) were already
write-only. The `alerts` pillar is not a local REST API resource
(`crates/uplink-agent/src/runtime/read_source.rs`), so exposure was IPC `Read` tier only.

Status: **resolved 2026-09-16**. Classification, conservative where a field could grant
access:

| Kind | Field | `Read` tier | Reason |
|---|---|---|---|
| Webhook, Discord, Slack | URL | `secret_set` only (unchanged) | the URL is the credential |
| ntfy | `topic` | withheld, `topic_set` | bearer capability on public servers |
| ntfy, Gotify | `server_url` | origin only (scheme, host, port), `server_url_set` | path may be a capability, userinfo a credential, query a token |
| ntfy, Gotify | token | `secret_set` only (unchanged) | credential |
| SMTP | `username` | withheld, `username_set` | half of the credential pair |
| SMTP | password | `secret_set` only (unchanged) | credential |
| SMTP | `host`, `port`, `tls`, `from`, `to`, `allow_private_networks` | shown | locate the relay and recipients, grant no access |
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

The channel form shows the origin or "set" with a Replace action, mirroring the channel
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
settings table directly (M1). Both residuals are now closed: the Gotify save-time check,
and the settings-table exposure by encrypting these fields at rest (see M1).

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

Status: **resolved 2026-09-15**, packaging completed later. `SECURE_DIRECTORY_SDDL` is now
`D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)` - SYSTEM and Administrators only, no `BU` ACE
(`crates/uplink-agent/src/secure_dir.rs`), asserted by
`secure_dir::tests::creates_protected_directory_and_quarantines_untrusted_owner`. On Unix,
`StoreConfig::ensure_data_directory` creates the data root `0700` and tightens an existing looser
directory, called from `StoreConfig::resolve` (`crates/uplink-store/src/config.rs`).
The two packaging gaps are closed: the packaged unit sets `UMask=0077` with
`StateDirectoryMode=0700` and `LogsDirectoryMode=0700`
(`crates/uplink-agent/dist/linux/arcane-uplink-agent.service`), and the Windows installer applies the
protected SYSTEM and Administrators DACL to the data directory (`packaging/windows/scripts/common.ps1`;
its install-directory SDDL grants Users read and execute only, which is the program files, not the data).
Status: resolved.

**Alert channel fields encrypted at rest (2026-09-17).** The fields F6 withholds at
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
  No IPC caller can reach the key through a channel id, see the next point.
- Reserved ids (extended 2026-12-29): channel secrets share the store with the agent's own entries,
  the data key and the local REST API token, and the caller chooses the channel id. Up to v1.5.0 only
  the exact data key id was refused, so an unelevated caller could reach the API token.
  `ReservedIds` (`alerts/secrets.rs`) is now the one list of internal entries, plus the prefix
  `arcane-uplink.` for later ones, matched as loosely as the Windows credential store matches names.
  `UpsertChannel`, `DeleteChannel`, `SetChannelSecret` and `TestChannel` refuse these ids. A channel
  already stored under one is never built, its secret is never read, and it is listed and reported as
  `Degraded`. Deleting it removes the configuration only, not the agent's secret. Tests:
  `alerts::service::tests::reserved_ids` and the `ReservedIds` tests in `alerts::secrets`.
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
  the alerts hub tests now assert that the raw stored bytes carry no sensitive value and deliver after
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
(`crates/uplink-collectors/src/network/linux/ebpf/mod.rs:231`). The invariant of this review is that the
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

The earlier webview host shipped with `"csp": null`. The UI rendered agent-sourced strings that
originate from untrusted sources - process names and paths, package metadata, rDNS names, AS names,
alert summaries, and error `message`/`reason` strings. No `dangerouslySetInnerHTML` or `innerHTML`
sink existed (verified by grep across the frontend), and React escaped by default, so there was no
XSS; but with no CSP, a single future raw-HTML or markdown sink turns an attacker-chosen
process name or DNS record into script execution inside the webview, which held IPC
capabilities.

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
`main` and add the check to the install test script.

### L5 (low, admin) `ARCANE_UPLINK_DATA_DIR` is honoured in privileged mode (resolved)

Resolved: `RuntimeConfig::resolve_with_override` now ignores the env var for privileged agents;
only an explicit `--data-dir` applies. The original analysis follows.

`RuntimeConfig::resolve_with_override` accepted the env var for privileged hosts
(`crates/uplink-agent/src/runtime/config.rs:69`). On Windows the custom directory is secured with
`secure_dir::ensure_secure_directory` first (`config.rs:115`) and only administrators can set the
machine environment of a LocalSystem service; on Linux the privileged path refuses the override
outright (`config.rs:127`, `RuntimeConfigError::UnsecurableOnLinux`). Recorded as an accepted,
correctly-reasoned design point rather than a defect.

## In-app updates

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

### Decision: `Install` is `Configure`-tier

The first version shipped `Install` as the only `Act` command (Windows: SYSTEM or elevated admin), which
refused the normal unelevated UI and so broke the one-click "Update to vX.Y.Z" entry. a later change moved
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
(`docs/architecture/contracts.md`), and the dispatcher's opt-in for `Act` pillars (the first version's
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
redirect to its object storage), not by a caller, and are not trusted for integrity. Since 2026-12-29
the agent follows the redirects itself: every hop is resolved, checked and pinned. The built-in host
may resolve to the local network (split DNS, an internal mirror); a host only a redirect names must be
public. Size caps:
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
game over for this boundary until such a release ships (release signing is covered in packaging/updater/README.md).

CI key custody: `UPDATER_SIGNING_KEY`/`_PASSWORD` (legacy names `TAURI_SIGNING_PRIVATE_KEY`/`_PASSWORD`)
and the rpm key `RPM_GPG_PRIVATE_KEY`/`RPM_GPG_PASSPHRASE` are Protected and scoped to the
`release-signing` environment, which only the release child pipeline's `release:sign` job declares
(`action: prepare`). Build and check jobs, which run repo code (`build.rs`) on runners MR jobs share,
produce unsigned installers and never receive the keys.

GitLab unpacks build artifacts over the signing job's checkout, where they can replace any file, so
`release:sign` runs nothing from that directory. Its inline script, in a digest-pinned image on a fresh
`general` container, keeps the keys out of the environment of every command before signing, fetches a
second checkout of `$CI_COMMIT_SHA` from GitLab outside the artifact directory, copies in only the
expected regular files (links are refused) and checks the prebuilt `xtask` binary against `XTASK_SHA256`.
It signs there, verifies every `.sig` against `updater.pub` (`scripts/ci/release-sign.sh`) and passes on
only the files it signed. `scripts/ci/check-gitlab-ci.py` fails if a step is missing, a script runs from
outside the second checkout, or another job references the keys or the environment.
`release:version` fails while the keys are visible to it.

The GitHub release token `WT_GITHUB_MIRROR_TOKEN` belongs in the `release-github` environment, which only
`release:github` declares. While its scope is wider, `release:sign` drops it and prints a warning.

Residual: the signer signs whatever the build jobs produced, so a compromised build host can get a
tampered installer signed. It may also reach the keys: GitLab's source shows no check that a job declared
the dotenv report its runner uploads, and those variables (`BASH_ENV`, `XTASK_SHA256`) reach
`release:sign`. No check inside the job can rule that out; release-only runners remove the MR jobs' path
to it. User actions (variable scopes, runner separation): `packaging/updater/README.md` "One-time GitLab
setup".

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
  for `subject.user == "arcane-uplink"`, unit `arcane-uplink-update.service`, verb `start` only (since
  2026-12-29 also `arcane-uplink-disk-setup.service`, B23). The agent account cannot stop, restart or start any other unit (behaviour test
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
- polkit 0.105 (older than any supported system) ignores `.rules` files: `StartUnit` is refused
  and the install fails closed with a message naming the rules file. No `.pkla` grants this start because a
  `.pkla` cannot scope by unit or verb. (The `.pkla` added on 2026-12-13 covers only
  `dev.arcaneuplink.configure-egress`; the former `org.freedesktop.policykit.check` rule was removed
  then, because polkit has no such action and never consulted it.)

### Tests

`crates/uplink-agent/tests/updates_pillar.rs` (Configure caller installs and reaches the hub; Read
caller refused; non-interactive token refused by the pillar; non-latest, not-newer and
URL/path-shaped versions refused; `Act`-labelled install refused for every caller; auto-update
enabled by an unelevated caller), `tests/act_tier_surface.rs` (no `Act` namespace anywhere, `updates` included),
`authz::tests` (classification table, `TierGate`), `crates/uplink-host/src/widgets/scope.rs` tests and
`uplink-host` router tests (widget windows), plus the per-feature suites of the updates pillar.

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
  disappears (`transport/windows.rs:448`, `:488`, `:523`). A user who creates the name before the
  agent cannot impersonate it (clients check the owner) and cannot stop it: the agent starts its
  collectors, retries the bind with backoff using the same flags and DACL, and reports the taken name
  as the health of its `ipc` entry (`crates/uplink-agent/src/host.rs`). Apps cannot connect while the
  name is held. The pipe name is unprotected by prefix, so the squat itself remains possible.
- **Windows peer identity.** Impersonation is held only long enough to open the thread token, with
  `OpenAsSelf=true` (anonymous-level clients fail), and a revert guard that aborts the process if
  `RevertToSelf` fails (`transport/windows.rs:78`, `:175`).
- **Client-side agent authentication.** Both transports verify the server's identity before use, and
  release builds of the UI use `ServerTrust::Privileged` (`transport/policy.rs:79`,
  `transport/windows.rs:596`, `transport/unix.rs:216`, `crates/uplink-host/src/ipc/client.rs` `server_trust`).
- **Elevated console agent (added 2026-09-25).** `console --privileged` lets a developer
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
  process happens to run as SYSTEM rather than exercising the BA case directly. Recorded under
  "Known limitations".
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
- **`Act` is confined to the `actions` pillar.** `dispatch::ACT_PILLARS` lists only `actions` (B17). For
  every other pillar no command enum has an `Act` namespace, and every `Act`-labelled request or
  subscription is refused for every caller tier - `Unimplemented` for a caller the authorizer would
  grant `Act`, `PermissionDenied` otherwise. Regression tests:
  `crates/uplink-agent/tests/act_tier_surface.rs` (added by this review),
  `crates/uplink-agent/tests/ipc_transport.rs:272` and `:288` (live transport, real platform
  authorizer), `crates/uplink-agent/src/dispatch.rs:415`.
- **Alert rules cannot enforce.** No alert rule action kills, blocks, throttles or deletes; alert actions
  only notify (`crates/uplink-core/src/action.rs`). Process and service control exists only as
  entity actions (B17), which no rule can reach.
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
- **No bundled kernel driver.** The agent never bundles or loads WinRing0 or any driver of its own. The
  ACPI thermal-zone CPU temperature (`crates/uplink-collectors/src/resources/windows/thermal_zone.rs`,
  PDH counter, no elevation) needs no driver. The one optional driver path is PawnIO (B15), which is
  user-installed, opt-in and described in "CPU package temperature through PawnIO".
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
  directory (`crates/uplink-agent/src/secure_dir.rs`). An existing directory is checked and
  re-secured through one handle that does not follow links and blocks renames of the directory
  meanwhile (`secure_in_place`). This closes the classic
  symlink/junction TOCTOU on the logs and custom data directories; no other agent-side path is
  derived from client input (there is no export/report path surface yet).
- **systemd hardening.** Ambient capability set limited to `CAP_BPF CAP_PERFMON CAP_NET_RAW
  CAP_NET_ADMIN` with a matching bounding set, `NoNewPrivileges=yes`,
  `MemoryDenyWriteExecute=yes`, `ProtectSystem=strict`, `RestrictAddressFamilies`,
  `SystemCallFilter=@system-service bpf perf_event_open`, `PrivateDevices`, `DeviceAllow=`
  (`crates/uplink-agent/dist/linux/arcane-uplink-agent.service`). The polkit rule grants the agent
  account only `org.freedesktop.policykit.check` (`dist/linux/50-arcane-uplink.rules`; removed on
  2026-12-13 as a no-op, see the owner annotation under the root action helper). Since
  the updater was added it also lets that account start `arcane-uplink-update.service` (B12), since 2026-12-29
  `arcane-uplink-disk-setup.service` (B23), and nothing else.
- **Supply chain.** `deny.toml` denies unknown registries/git sources, yanked crates and
  copyleft licences, with each exception annotated; `uplink-ebpf`'s dual MIT/GPL-2.0 is isolated
  outside the workspace (`deny.toml`). No committed signing key material: `packaging/windows/dev-keys`
  contains only `.gitkeep` and its contents are git-ignored (`packaging/windows/.gitignore:4`).
- **`unsafe` inventory.** 22 files contain `unsafe`, concentrated in Win32/eBPF/raw-socket FFI; the
  highest-risk block (the pipe/DACL code, 24 uses) carries per-call SAFETY comments, owns every
  handle through RAII wrappers, and frees Win32-allocated descriptors exactly once
  (`transport/windows.rs:65`, `:317`, `:366`). No `unsafe` appears in any code path that parses
  untrusted IPC input.

## Known limitations

Each row is open, accepted and not fixable inside this repository's checks.

| Limitation | Why it stays open |
|---|---|
| No `cargo-fuzz` targets for the `uplink-proto` decoder | Fuzzing needs `cargo-fuzz` and a nightly toolchain, which `rust-toolchain.toml` does not pin. Decoder robustness is argued under "Verified clean" (length before allocation, no `unsafe`, decode errors become `BadRequest`) and covered by the golden-frame and protocol tests, but is not fuzz-proven |
| No live end-to-end upgrade test | Needs two releases signed with the production key. Signature and installer behaviour are tested in `crates/uplink-agent/src/updates/verify.rs` and the installer suites, see "In-app updates" |
| Windows service install is verified statically | Quoting, install-directory ACL and the ProgramData DACL are checked; a live DACL check under LocalSystem and service start need elevation and a real install, run from the VM install checks in `packaging/windows/README.md` |
| Live polkit prompts and group membership | Need a real Linux desktop session; covered by the polkit rule tests (`packaging/linux/tests/polkit-rules.test.mjs`) and the install suites only |
| No live test of a release-mode UI accepting an elevated `console --privileged` agent's administrator-owned pipe | Needs a real elevated process and a release UI build; argued statically under "Elevated console agent" and asserted by an inline comment in `privileged_trust_refuses_a_user_owned_pipe_server` |
| Secret store path (M5), IPC connection cap on Linux (L1), unchecked `--log-dir` (L2), unknown data coerced to 0 (L3) | Low severity and reachable only by an administrator or by malformed local package data; none crosses a privilege boundary. The fix for each is in its finding |
| No code signing on Windows | Decision recorded in `packaging/windows/README.md`; UAC prompts for the helpers (B19, B20) and the PawnIO installer show "Unknown publisher" |
| UAC prompts, driver loading, polkit authentication and the helpers were not exercised live | Each section states what was verified by tests and what was not |

## Verification

- `cargo test -p uplink-agent --test act_tier_surface` is the boundary test added by the initial review: it fails when any pillar other than `actions` gains an `Act` namespace.
- Every later section lists the unit and integration tests that cover its boundary and what could not be verified without a real elevated run.

## Resolution of M2 and L4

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

## Requests through a proxy

Added 2026-12-29. `ProxyRouter` (`crates/uplink-core/src/net_guard/proxy.rs`) decides for each request
and each redirect hop; `Route::configure` (`net_guard/client.rs`) builds the client for that decision.
`HttpSender`, `RedirectingClient` (updates, GeoIP) and `HttpCheck` all use both. `reqwest` never reads the
proxy variables itself, because every client is built with `no_proxy()` first. TCP, TLS, DNS, ping and
trace checks and mail always connect directly.

**What still holds.**

| Destination | Goes |
|---|---|
| Refused scheme, embedded credentials, literal address the policy refuses | nowhere, before any lookup |
| Name with at least one address the policy refuses | nowhere, bypassed or not |
| Name whose addresses the policy allows but which are not all public | direct, pinned |
| Bypassed name or address | direct, pinned, same address rules |
| Any destination of a check that allows private networks | direct, pinned |
| Single-label, `.local`, `.internal`, `.localhost` or `.home.arpa` name | direct, pinned; "could not be resolved" when unknown |
| Public name, public literal address, or a name this computer cannot resolve within 3 seconds | to the proxy, by name |

The proxy's own address is resolved, checked and pinned. It may be on this computer or the local network.
Link-local (which includes the cloud metadata address), multicast, broadcast, unspecified and reserved
addresses are refused.

**What does not hold.** The proxy resolves the name again and connects itself, so the checked address cannot
be pinned. For a name this computer cannot resolve, the agent does not know where it leads. A caller of the
`Egress` class can therefore make the proxy try any dotted name and port the proxy can reach, and learns
the HTTP status or that the proxy refused. Limiting that is the proxy's job. Accepted, because networks
without external DNS work in no other way.

**Failing closed.** An environment variable that is set but holds no usable `http://` or `https://` proxy
fails the requests that would need it, instead of connecting directly. Redirects are not followed with
`reqwest::Proxy::custom`: its callback is synchronous, so it cannot resolve a name, and `reqwest` connects
directly and unpinned when it returns an error.

**Sign-in data.** User name and password are kept apart from the address, are never part of `Display` or
`Debug`, and are sent only to the proxy as `Proxy-Authorization` (inside `CONNECT` for HTTPS). Over an
`http://` proxy they cross the network in clear text. HTTP 407 is reported as a proxy error, and an HTTP
check shows no address when it went through a proxy.

**The saved setting.** `ProxyService` (`crates/uplink-agent/src/runtime/proxy.rs`) loads it before the agent
sends anything. `SetProxy` and `TestProxy` are `Privileged`: whoever chooses the proxy sees the host names the
agent contacts for every user and can block updates.

- **Where it is.** Mode, address and bypass list are the settings row `agent.proxy`. User name and password are
  one secret store entry, `arcane-uplink.proxy-login`, a reserved id no alert channel can name.
- **Write-only.** `ReadCommand::Proxy` is `Read` tier and returns the address, the bypass list, the proxy in
  use and whether a user name and password are stored. Any local user can therefore see the internal names in
  the bypass list. The local REST API has no proxy resource.
- **Bound to one address.** The entry names the scheme, host and port it belongs to and is used for no other.
  Saving another address without a new password deletes it, `https://` to `http://` included. If the service
  stops between the two writes, the entry does not match the saved address, and the next start deletes it.
- **Unreadable setting.** Requests that would need a proxy fail instead of connecting directly, until an
  administrator saves the setting again.
- **Test.** `TestProxy` takes no input. It requests the fixed update address with the saved setting, at most
  once in 10 seconds for all callers, and returns whether the proxy was used and a fixed text or the HTTP status.
- **Limits.** Address 300 bytes, 128 bypass entries of 255 bytes, user name 128 bytes, password 256 bytes.

Tests: `runtime::proxy::tests`, `crates/uplink-agent/tests/proxy_setting.rs`,
`alerts::service::tests::reserved_ids`, `authz::tests::privileged_rows_are_exactly_the_standing_machine_wide_changes`,
`crates/uplink-core/tests/proxy_routing.rs`, `crates/uplink-agent/tests/proxy_environment.rs`,
`alerts::service::tests::proxy`, `http_clients::tests`, `updates::download::tests` and
`reachability::checks::http::tests`.

## Removed: elevated consent helper

Boundary B13 was a Windows helper, `uplink-agent elevated-consent`, that let an unelevated app run one egress-capable reachability command with a single UAC prompt. It is deleted (2026-12-02) and kept in this review only so the reasoning is not lost.

- **Why it existed.** `ConsentGate::check` reads the connecting client's impersonated token (`query_pipe_client` in `crates/uplink-proto/src/transport/windows.rs`). Elevating the agent, or running it as a SYSTEM service, cannot satisfy that check, and an existing connection cannot be elevated afterwards. The only way to present an elevated token is for an elevated process to make the call, so the app asked Windows to start the helper elevated and the UAC prompt was the consent
- **Why it was removed.** Its only allow-list row, reachability `UpsertTarget`, moved to the `Egress` class that any interactive user may run, so the allow-list was empty and the helper performed nothing. The app side left with the webview host. A later edit re-adding a row would have re-opened B13, so the subcommand and `crates/uplink-agent/src/consent/` (allow-list, request parsing, helper and its audit log) were deleted. `uplink-agent elevated-consent` now fails as an unknown command (`cli::tests::elevated_consent_is_an_unknown_command`)
- **What replaced it.** The per-action UAC helper (B19, "Per-action UAC helper (Windows)") reuses the reviewed request-passing shape for entity actions. `ConsentGate` and `ConsentPolicy` in `authz.rs` are unrelated to the helper and unchanged
- **Lesson kept.** Adding a field to an envelope that an elevated process reads needs the literal on both sides (app and helper) updated in the same change, because a default on the agent side keeps both suites green while nothing exercises the new input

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

**Folders that hold protected paths.** Deleting a folder deletes what is inside it, so on both systems a path that is an ancestor of any protected root is `Denied`, compared by whole path components with each system's case rules (`PathPolicy::check_normal`). The roots are the agent folders, the users roots, every known profile and the current one, active swap files, the denied `/var/lib` folders and the Windows system, program and `ProgramData` folders. On Linux `/var/lib`, `/var/log` and `/var/home` are also denied themselves (`/var/home` counts as a users root), while `/var/lib/<app>` still warns and `/var/log/<app>` stays allowed; `/nix`, `/ostree` and `/sysroot` are denied with everything inside them.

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
- The Session Manager resolves each stored path as SYSTEM at the next boot, so an item is registered only when no folder above it can be changed by anyone but SYSTEM, Administrators or a service account (owner and permission list, `delete/restart_guard.rs`); the volume root may let users create new folders. Everything else, including files in user profiles, is reported as a failure and stays. Permissions that an administrator loosens after scheduling are not covered

Tests: `actions::windows::tests` (dependents ordering, restart, timeout, disabled, policy before control, process identity and policy, hosted services, holder re-verification, services not run by a holder, what is scheduled at restart; live: ending the test's own child process, the system folder refusal, delete, measure and lock holders in a scratch folder), `actions::windows::errors::tests`, `actions::windows::scm::tests`. Not verified live: no service was stopped or started and no removal at restart was registered while writing this section.

**Linux operations.** `LinuxEntityExecutor` forwards every action to the root action helper (B18); the helper performs them (`crates/uplink-agent/src/act_helper/ops/`). Limits:

- Only system `.service` units can be stopped, started or restarted; user units, sockets, timers and other unit types are refused. The name is checked by the policy as sent and again as the canonical unit id systemd resolves it to, so an alias cannot reach a protected unit. A stop or restart also stops the active units that `Requires=` or `BindsTo=` it (systemd's own propagation, at most 64 units examined); they are listed and must be included explicitly, and each service among them passes the policy. systemd's own refusals (`RefuseManualStop=`, masked units) reach the user with systemd's text
- Paths on network file systems (`nfs`, `nfs4`, `cifs`, `smb3`, `fuse.sshfs`, `9p`, `ceph`, `glusterfs`) are not deleted: root squashing and per-user share credentials make results as root unpredictable. Deletes never follow a link anywhere on the path and stay on the target's own mount
- Unlinking a file a process holds open succeeds on Linux, but its space is freed only when the last holder closes it. A force delete looks for such files afterwards and reports how many are still open; nothing is scheduled for removal at restart
- Ending a process that belongs to a service whose unit restarts it only restarts it; a graceful end that does not finish within 5 s says so and names the unit

Tests: `actions::tests` (limits, protected paths never reach the executor, acknowledgement, resolved-process recheck, quick and slow jobs, foreign ids, cancel, `Busy`, shutdown, watch tokens, refusals readable by token, tier re-check), `actions::jobs::tests`, `actions::policy::tests`, `actions::audit::tests` (capped context, `entity_rows_never_reach_the_alerts_actions_log`), `authz::tests::linux_act_uses_the_class_action_and_windows_needs_elevation`, `act_class_of_a_request_fails_closed_to_change`, `tests/act_tier_surface.rs` (`actions_pillar` module), `runtime::read_source::tests::entity_actions_are_not_exposed`, `uplink-host` `fallback::tests::entity_actions_need_the_agent`, `packaging/linux/tests/polkit-rules.test.mjs`. Not verified live: no action was performed and no polkit prompt was shown while writing this section.

## Root action helper (Linux)

The Linux agent runs as `arcane-uplink` without the rights to end other users' processes, delete their files or control services. Entity actions (B17) go to a root helper started by systemd per connection (decision D20): `arcane-uplink-act.socket` (`Accept=yes`, at most 4 connections) spawns one `arcane-uplink-act@.service` instance (systemd closes a connection beyond that at once) running `uplink-agent act-helper` with the connection as stdin and stdout; it serves one request and exits. Socket activation was chosen over a polkit `.rules` grant so it works on polkit 0.105 (Ubuntu 22.04) and adds no rule letting the agent account start root units. This adds boundary B18.

**Who can connect.** The socket is `/run/arcane-uplink-act.sock`, mode 0600, owned by `arcane-uplink`, directly in root-owned `/run`, so no other account can connect or replace it. The helper reads `SO_PEERCRED` and exits without reading a byte unless the peer is that account. The agent refuses a socket not served by root.

**What the helper re-checks, in order.** One request line of at most 64 KiB within 10 s, protocol version 1, unknown top-level fields refused (`act_helper::protocol`); limits and the safety policy on the request (`ActionPolicy::check_request`, the same code the agent runs); the subject - the app process the agent saw on its own socket, by pid, `/proc` start time and effective uid - must still exist unchanged; polkit `CheckAuthorization` for that subject with `dev.arcaneuplink.act` (`Change`) or `dev.arcaneuplink.inspect` (`Inspect`), user interaction allowed, asked by the helper as root; the subject again (polkit may have waited); then the operation, which passes every resolved target (canonical unit id, path opened without following links, live process) through the `TargetGuard`. Any later line other than `Cancel`, a second request included, cancels the job; so does the agent hanging up. Progress is sent at most 10 times a second. One journal line per request records the job, the caller and subject uids, the command kind and the outcome (`journalctl -u 'arcane-uplink-act@*'`).

**polkit owner annotation.** polkit lets only root, or an account named in an action's `org.freedesktop.policykit.owner` annotation, ask about a subject that runs as another user (polkit(8); `may_identity_check_authorization` in polkit's interactive authority). `dev.arcaneuplink.act` and `dev.arcaneuplink.inspect` name `unix-user:arcane-uplink`, so the agent's own check (B17) can reach the app's process at all; the helper needs no annotation as root. `dev.arcaneuplink.configure` and `dev.arcaneuplink.configure-egress` carried no annotation, so on every polkit version the agent's checks for them errored for any app user other than root, and every Linux settings-tier write was refused; since 2026-12-13 all four actions name the agent account. The annotation lets a compromised agent account ask polkit about any process for these actions too, which for `configure` can raise an administrator prompt in that user's session, the same residual risk as for `act`.

**Hardening.** Root with `CapabilityBoundingSet=CAP_KILL CAP_DAC_OVERRIDE CAP_DAC_READ_SEARCH CAP_FOWNER CAP_SYS_PTRACE`, `NoNewPrivileges`, `ProtectSystem=full` (`/usr`, `/boot`, `/efi`, `/etc` read-only behind the policy's own deny list), kernel tunables, modules, logs, cgroups, clock and hostname protected, namespaces, realtime and set-uid restricted, `MemoryDenyWriteExecute`, native syscalls only from `@system-service` (which includes `pidfd_open` and `pidfd_send_signal` on systemd 249 and 257), `AF_UNIX` only with a private network namespace (the system bus is a path socket and stays reachable), `RuntimeMaxSec=1h`, idle I/O priority. `ProtectHome` and `PrivateTmp` stay off on purpose: user files in `/home` and the real `/tmp` are what the actions delete and measure.

**Opting out.** `systemctl mask --now arcane-uplink-act.socket`; the maintainer scripts leave a masked socket alone, so the mask survives upgrades. The agent then reports every action `Unavailable`, as it does in the AppImage, which ships no units.

**Residual risk, accepted.**

- A compromised agent account can make the helper ask polkit for any subject process it can name, which raises an authentication prompt in that user's session; nothing runs unless someone authenticates
- With `auth_admin_keep` a kept authorisation is reused for about five minutes. Current polkit (read from `polkitbackendinteractiveauthority.c` on the main branch) stores and matches it per `unix-process` subject - pid, start time and uid - not per session, so within that window a compromised agent account can have the helper act again for the same still-running app process, within the safety policy, without a new prompt. Whether polkit 0.105 (Ubuntu 22.04) matches the same way is not verified
- The helper acts with root's reach inside the policy: it ends any non-critical process and deletes any unprotected path, including other users' files, for a user who authenticated as an administrator
- A folder is measured by path after it was opened without following links, so a link swapped in between could redirect a measurement (read-only; deletes are handle-relative and not affected)

Tests: `act_helper::protocol::tests` (oversize, unknown fields, other versions, a second request, cancel-safe line reads), `act_helper::tests` (a peer that is not the agent account is refused before any read, a polkit refusal or error runs nothing, a changed subject is refused before polkit, protected paths never reach the operation, progress then exactly one result, `Cancel`, EOF and a second request cancel a long operation), `act_helper::auth::tests`, `act_helper::shipped` (socket owner and mode, sandbox and capability set, both units in the deb, rpm and tarball, the owner annotation), `act_helper::ops::*::tests`, `actions::linux::tests` (no socket means `Unavailable` and the reinstall message, progress relayed, cancel sent and the connection dropped after the grace), `packaging/linux/verify-units.sh` (`systemd-analyze verify` of both units, the socket's enabled state across install, upgrade and remove in `scriptlet-upgrade-test.sh`). Not verified live: no request reached a running helper, no polkit prompt was shown and the kept-authorisation matching was not observed on a real polkit while writing this section.

## Disk health helper (Linux)

SMART data of a SATA disk is read with an ATA command, which the kernel allows only with `CAP_SYS_RAWIO`; the health log of an NVMe disk needs `CAP_SYS_ADMIN` (`scsi_cmd_allowed` and `nvme_cmd_allowed` in Linux 6.12). With a disk device either capability also allows writing to the disk. The agent parses network data, so it gets neither: `arcane-uplink-agent.service` keeps `PrivateDevices=yes`, an empty `DeviceAllow=` and its four capabilities. A root helper reads the disks instead. This adds boundary B22.

**Shape.** `arcane-uplink-smart.socket` (`Accept=yes`, `MaxConnections=1`) starts one `arcane-uplink-smart@.service` per connection, running `uplink-agent smart-helper`. The agent connects every 10 minutes, only while disk health is turned on (off by default), and only when the machine has a disk that can answer. systemd closes a second connection instead of queueing it; the agent takes an empty answer as busy, asks again after 30 s, and reports the helper as broken after the fifth in a row.

**What the caller controls: nothing but the moment.** Only the agent account can open the socket, and the helper compares `SO_PEERCRED` with that account before it opens anything. It never reads from the connection and takes no arguments, so there is no request to validate. It lists the disks in `/sys` itself and answers with one JSON line: kernel disk name and passed, failing or the reason why it is unknown. No serial numbers, attributes or `smartctl` output cross the boundary.

**What it starts.** Only `/usr/sbin/smartctl`, never by name, with an empty environment, and only while the file belongs to root and neither its group nor others can write it. The arguments are fixed except for the disk name from `/sys` and its type: `--json=c -H -n standby,3 -d <sat|scsi|nvme> /dev/<disk>`. `-H` only reads, and `-n standby` leaves a sleeping disk alone.

**What it never asks.** Virtual disks, USB disks and disks behind a RAID driver, by `/sys` before any device is opened: some USB bridges misbehave on ATA commands, and a RAID controller answers for the array. SCSI disks that are neither SATA nor SAS are not asked either.

**Hardening.** The protections of the action helper, plus `ProtectSystem=strict`, `ProtectHome=yes`, `PrivateTmp=yes`, `DevicePolicy=closed` and `RuntimeMaxSec=2min`. Each exception and its reason:

| Exception | Needed for |
|---|---|
| `CAP_SYS_RAWIO` | ATA commands to SATA disks |
| `CAP_SYS_ADMIN` | the health log of NVMe disks. `@system-service` leaves out `@mount`, so it cannot remount the read-only file system, and `RestrictNamespaces` stays on |
| `DeviceAllow=block-sd r` | SATA and SAS disks |
| `DeviceAllow=block-blkext r` | NVMe disks, which have a dynamic number of the shared major `blkext`; partitions of other disks can have one too |
| no `PrivateDevices=` | it hides the disks and drops `CAP_SYS_RAWIO` |

**Residual risk, accepted.**

- `r` limits how a device is opened, not what the two capabilities allow on it. Code running inside the helper could write to every disk with SG_IO or an NVMe command. What keeps that away is that the helper takes no input and that `smartctl` parses only what the disks answer
- A disk with hostile firmware feeds `smartctl` as root. The sandbox has no network and a read-only file system, but the previous point applies
- A compromised agent account can start a check at any time, one after the other. It costs disk commands, not sleep: a disk in standby stays there

To turn it off for a machine: `systemctl mask --now arcane-uplink-smart.socket`; the maintainer scripts leave a masked socket alone. Units of the agent tarball are files in `/etc/systemd/system`, which systemd cannot mask; there, leave the switch in the app off.

Tests: `smart_helper::linux::tests` (another account, root included, gets nothing and no disk is read; what the peer sends changes nothing; a failed check sends nothing), `smart_helper::shipped` (socket owner and mode, two capabilities, devices, every protection of the action helper, no access for the agent's own unit), `act_helper::shipped` (all helper units in the deb, rpm and tarball), `resources::linux::smart` in `uplink-collectors` (device mapping, disks that are never asked, standby, failed open and unsupported, fixed path and arguments, a changed `smartctl` refused), `packaging/linux/verify-units.sh`. Checked live in an Ubuntu 24.04 container with the built agent (systemd 255, smartctl 7.4, virtual disks): another account cannot open the socket, root gets an empty answer, a second connection is closed at once; in the sandbox a disk opens for reading and not for writing, an ATA command is refused without `CAP_SYS_RAWIO`, and mounting fails. Not checked: a real SATA or NVMe disk, and SELinux on Fedora.

## Disk health setup (Linux)

The packages only suggest `smartmontools`, because it starts its own service `smartd`. The app can install it on request and turn a stopped or disabled `arcane-uplink-smart.socket` on again. Both need root, so a oneshot of its own does it: `arcane-uplink-disk-setup.service`, running `uplink-agent disk-setup-helper`. This adds boundary B23.

**Who may ask.** `SetUpDiskHealth` is `ConsentClass::Privileged`, on Linux polkit `dev.arcaneuplink.configure` (`auth_admin`), so an administrator authenticates every time. The command carries no data. Reading the state is a plain `Read` and names only what is missing.

**What the agent account gains: the start of this unit.** The polkit rule matches the account, the unit name and the verb `start`, as for the updater. The helper takes no arguments, and reads no file, environment or socket the agent could write. It learns what is missing from `/etc/os-release`, `/usr` and systemd, and answers with its exit status, which the agent reads from systemd.

**What root does.**

- Install `smartmontools`, a constant, with `apt-get` on Debian and Ubuntu relatives and `dnf` on Fedora and RHEL relatives. `ID` and `ID_LIKE` decide, not the tool that is present. Every other distribution, a system started by ostree and a read-only `/usr` are refused; the app shows the command instead
- Never remove or upgrade another package. apt: `--no-remove`, and `--simulate` must not list an installed package. dnf: every installed name is passed to `--exclude`, so the solver has no newer version to choose
- Never add a package source, key or file. Signature checks stay as the system configures them
- `systemctl enable --now arcane-uplink-smart.socket`, only when it is not masked. systemd refuses the command for a masked unit as well

**Package manager in use.** The helper waits up to 2 minutes while another program holds a lock of dpkg, apt, dnf or rpm, then ends without a change. It and the updater hold `/run/arcane-uplink-packages.lock` (root only) while they install, so they never run together, and the agent refuses the setup while an update runs. As for the updater, nothing ends a running package manager (`TimeoutStartSec=infinity`, `KillSignal=SIGCONT`).

**Residual risk, accepted.**

- A compromised agent account can start the setup without an administrator: polkit sees only the account. It then gets an authentic `smartmontools` from the sources of this system, a download of the package lists, and the disk health helper (B22) turned on again after someone disabled it without masking it
- "The sources of this system" includes third-party ones an administrator added. Neither apt nor dnf can tell them from the distribution's own across distributions, so a source that offers its own `smartmontools` can win, as with a manual install
- The unit has the same few protections as the updater, because maintainer scripts run in it

To turn it off for a machine: `systemctl mask arcane-uplink-disk-setup.service` (deb and rpm; the tarball's units cannot be masked).

Tests: `disk_setup::plan` (distributions, image based, masked, stopped and disabled), `disk_setup::helper` (fixed commands, package lists only when needed, no other package changed, waiting for a lock), `disk_setup::control` (nothing starts while blocked or not needed, a restarted agent finds the running and the failed setup), `disk_setup::shipped` (unit content and packaging), `agent_pillar` and `authz` (elevation), `packaging/linux/tests/polkit-rules.test.mjs`, `packaging/linux/verify-units.sh`.

Checked on 2026-12-29 with a debug build in systemd containers (Debian 13 with apt 3.0, Fedora 45 with dnf5, AlmaLinux 10 with dnf 4): package missing, package missing with the socket off, a held package manager lock that is released and one that is not. On Debian and Fedora also: only the socket stopped or disabled, masked socket (also when the agent account starts the unit itself), no network, a dependency that would upgrade an installed package (nothing changed), an update that runs or holds the package lock, a restart of the agent meanwhile, other units and verbs refused to the agent account, and a group member without administrator rights refused. On Debian: `systemctl stop` during the installation waits for its end. Not checked: SELinux enforcing, Ubuntu, real disks.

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

## Flatpak desktop app (Linux, 2026-12-29)

The desktop app can run as a Flatpak and use the agent the deb, rpm or tarball installed on the host. The agent is not in the bundle. The sandbox gets the host's `/run/arcane-uplink` folder and nothing else of the agent. This adds boundary B21: how a sandboxed app decides that the program behind the socket is the agent. The agent's own checks (B2, B3) do not change: it sees the real uid, gid and pid of the sandboxed app, so socket mode, group admission, start-time pinning and polkit work as for any other client.

**Why the ordinary rule is not enough.** Outside Flatpak the app accepts a server that runs as root or as the account `arcane-uplink` (`unix_server_trusted`). Flatpak runs the app in a user namespace that maps only the app's user. The kernel reports every other uid as the overflow uid (`/proc/sys/kernel/overflowuid`, normally 65534), and the sandbox has no `arcane-uplink` account entry, so the ordinary rule refuses the real agent.

**The rule** (`check_unix_server` and `FlatpakEndpoint` in `crates/uplink-proto/src/transport/policy.rs`). The ordinary rule runs first and is the only rule outside a Flatpak and for every other endpoint. A server it refuses is accepted only when all of this holds:

1. The app runs in a Flatpak. The only evidence is the regular file `/.flatpak-info` (`crates/uplink-core/src/flatpak.rs`), never the variable `FLATPAK_ID`, which any program can set
2. The endpoint is exactly `/run/arcane-uplink/agent.sock`. A development build uses another path and is not covered
3. `SO_PEERCRED` reports the overflow uid, read from the kernel at every connect. When it cannot be read, nothing is accepted
4. The folder `/run/arcane-uplink` is a real folder, not a link, and shows the same overflow uid
5. The app's own uid is not the overflow uid, because such a client cannot tell its own user from any other
6. The folder gives its group no write access and others no access at all (`mode & 0027 == 0`). The real folder is 0750
7. The folder's group and the server's group (`SO_PEERCRED`) both show the overflow gid (`/proc/sys/kernel/overflowgid`), or are the group `arcane-uplink` by name. The only group a Flatpak maps and names is the primary group of the app's user, so this refuses a group that is known to be another one. The name matters when `arcane-uplink` is that primary group, for example after `sg arcane-uplink`

**Why the path carries the trust.** The overflow uid says only "not the app's user", and root and every other account show the same one, so an equal uid on folder and server does not say who they are. On the host `/run` is writable by root alone and `/run/arcane-uplink` by the agent's account alone (0750), so no other user can put a socket there. Inside the sandbox this argument does not hold: `/run` belongs to the app's user there, who can create the folder when the host has none. Such a folder and a socket served by that user show the user's own uid, and points 3 and 4 refuse them.

**Why the real agent always passes points 6 and 7.** The unit sets `User=`, `Group=` and `RuntimeDirectoryMode=0750`; systemd sets mode and owner of the folder again at every start, also when the folder was kept. The tmpfiles.d fallback uses the same values, and deb, rpm and tarball install the same two files. The agent never changes the folder. An administrator who widens the folder with a drop-in, or runs the agent under another group that is the user's primary one, gets the "could not be verified" message in the Flatpak; the native app is not affected.

**Remaining limit: a wrong owner with the right mode and group.** On the host, root can give `/run/arcane-uplink` to another ordinary account, or stop the agent and start that account's server in it. The native app refuses such a server by its uid. The Flatpak refuses it when the folder is open to others or writable by its group, or when a group involved is the primary group of the app's user and is not `arcane-uplink`. With no access for others the kernel also keeps the app out unless its user is in the folder's group. What is left: the folder is 0750 (or tighter), its group is `arcane-uplink` or another supplementary group of the app's user, and the server's own group is not the primary group of that user. The Flatpak then accepts the server, because it sees exactly what it sees of the real agent. Only root can create this state; an ordinary account cannot.

**Looked at and not used.** Each of these is either no evidence or would refuse the real agent:

- Mode, owner and group of the socket: whoever serves it chooses the mode, the owner shows the overflow uid for everyone, `--socket-group` may set another group, and the socket can be gone a moment after a successful connection when the agent stops
- The server's supplementary groups (`SO_PEERGROUPS`): all show the overflow gid, and their number depends on the host's group file
- The app user's own membership: supplementary groups show the overflow gid too. A successful connection through a folder closed to others already proves it
- The server's process and its security label: the process is outside the pid namespace, and labels exist only on some distributions

**What a user can fake.** Anyone can start a program with plain `bwrap`, a self-made `/.flatpak-info` and any folder mounted over `/run/arcane-uplink`, and serve that socket from a subordinate uid that also shows as the overflow uid. The app then trusts a fake agent. This works only for processes the same user starts and only in their own mount namespace: it reaches no other user's app and not the agent, and that user can already replace or modify their own copy of the app. On the host only root can create `/.flatpak-info`.

**Not supported: setuid `bwrap`.** Some systems install `bwrap` setuid root instead of using user namespaces. The app then sees the agent's real uid but no account name for it, so nothing separates the agent from another system account. The rule stays closed (`EndpointProblem::UnsupportedFlatpak`), and the app says that this Flatpak setup is not supported and names the deb, rpm and AppImage. An agent that runs as root is still accepted there by the ordinary rule. Current `bwrap` (0.12) refuses to run setuid.

**Pids.** The host's processes are outside the sandbox's pid namespace, so the app sees the agent with pid 0. No client-side decision uses the server's pid; it appears only in the refusal's log text, where 0 is shown as unknown. On the agent's side a peer with pid 0 has no process to pin and is refused every action that needs polkit, as before. The single-instance check of the app (`crates/uplink-app/src/platform/single_instance.rs`) compares the uid of the peer and no longer fails when its pid is hidden.

**Run folder.** The unit sets `RuntimeDirectoryPreserve=yes`, because a running sandbox keeps the folder it started with. Files in the folder now survive a restart: a stale socket is replaced after a connection attempt shows that nobody serves it, anything that is not a socket makes the agent refuse to start, and the lock file is meant to stay. Only the agent's account can write there. The deb, rpm and tarball removal scripts delete the folder.

Tests: `transport::policy::tests` (the accepted case and each refusal: outside a Flatpak, another endpoint, the app's own user as server or folder owner, no folder, a client with the overflow uid, an unreadable overflow uid, a real uid without an account, a folder open to others or writable by its group, the user's primary group on the folder or the server; the modes read from the shipped unit and tmpfiles.d file are accepted; the unchanged rule for every combination of identities outside a Flatpak), `transport::unix::tests`, `flatpak::tests`, `shell::degraded::tests` (the wording), `runtime::supervision::tests::the_socket_folder_outlives_restarts_and_goes_with_the_package`, and the run folder rows of `packaging/linux/scriptlet-upgrade-test.sh`. Checked by hand on a real kernel with `unshare` in place of Flatpak (own user mapped, own pid namespace, a file at `/.flatpak-info`): the agent account was accepted and every refusal above except the unreadable overflow uid was seen. Points 6 and 7 were checked with the client code under `bwrap` 0.12 with the id maps and account files Flatpak gives an app: the agent's account was accepted with a private primary group, a shared one (`users`) and `arcane-uplink`, and so was an agent run by root; another account's server in a 0755 folder of its own or of root was refused, and the remaining limit was seen as described. Not verified live: points 6 and 7 in an installed Flatpak.

## Read access to /etc/sudoers.d (Linux, 2026-12-31)

The system-file watch covers `/etc/sudoers.d`. Fedora and RHEL ship it as 0750 `root:root`, so the agent account could not watch it. The rpm, and the agent tarball where the account cannot read the folder, add the ACL entry `u:arcane-uplink:r-x` through `tmpfiles.d`. Debian ships the folder 0755, so the deb adds nothing. This adds boundary B24.

**What the account can now see.** The names, sizes, times, owners and modes of files in the folder, not their contents: the files are 0440 `root:root`, and the watcher does not open them. A file there that is readable by everyone (0644, say) was hidden only by the folder, so the account can now read it. The paths of changed files appear in events, so app users who can read events learn those names.

**What it cannot do.** Create, rename or delete anything in the folder; the folder's mode and owner are unchanged.

**Why not `CAP_DAC_READ_SEARCH`.** The capability would let the agent read every file on the machine, `/etc/shadow` and private keys included.

**Removal and opting out.** Final removal of the rpm and `uninstall.sh` remove the entry when `setfacl` exists; without it the entry stays for the account, which is not deleted either. An empty `/etc/tmpfiles.d/arcane-uplink-sudoers.conf` keeps the entry from being applied again. While it is set, `rpm -V sudo` reports the folder's mode as changed ([Troubleshooting](../user/troubleshooting.md)).

Tests: the `/etc/sudoers.d` rows of `packaging/linux/scriptlet-upgrade-test.sh`. Not verified live: SELinux in enforcing mode.
