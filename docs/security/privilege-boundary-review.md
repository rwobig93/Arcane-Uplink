# Privilege boundary security review (item 4-3)

Static review of `uplink-agent` as a local privilege-escalation and abuse target, plus the IPC
surface, privileged operations, data paths, untrusted input handling and supply chain around it.
Date: 2026-09-15. Method: source review plus targeted `cargo test` and greps. No elevated
operation was performed (no service install, no driver load, no live polkit prompt).

Audience: agents and maintainers. Every finding carries a severity, whether it is reachable by an
unelevated local user or only by a local administrator, a `file:line` pointer, and a recommended
fix. This review reports fixes as recommendations; it does not implement them. The only code added
is a boundary test (`crates/uplink-agent/tests/act_tier_surface.rs`).

## Trust boundaries

| # | Boundary | Who is on the low side | Enforced by | State |
|---|---|---|---|---|
| B1 | UI process -> agent (Windows named pipe `\\.\pipe\arcane-uplink`) | any interactive local user | pipe DACL + `PIPE_REJECT_REMOTE_CLIENTS` + token impersonation (`crates/uplink-proto/src/transport/windows.rs:175`, `crates/uplink-proto/src/transport/policy.rs:47`) | holds |
| B2 | UI process -> agent (Unix socket `/run/arcane-uplink/agent.sock`) | members of group `arcane-uplink` | socket mode 0660 + `SO_PEERCRED` + start-time pinning (`crates/uplink-proto/src/transport/unix.rs:85`, `:131`) | holds |
| B3 | Request tier -> privileged operation | any admitted client | authorisation middleware before dispatch (`crates/uplink-agent/src/dispatch.rs:241`) | holds; Windows egress-capable commands now additionally require elevation, see F4 |
| B4 | Agent -> outside world (notifier HTTP, SMTP, probes) | any `Configure`-tier caller | shared egress guard (`crates/uplink-core/src/net_guard/`), probe volume bounds (`reachability/common/limits.rs`), and a consent gate on egress-capable `Configure` commands (`reachability/consent.rs`) | F2, F3, F4 fixed |
| B5 | Agent secrets -> any reader | any `Read`-tier caller, any local user with DB read access | keyring / 0600 file + write-only IPC contract (`crates/uplink-proto/src/alerts.rs:10`) | holds; error strings are URL- and token-free, see F1 |
| B6 | Agent data dir / logs -> other local users | any local user (Windows), group members (Linux) | directory ACL/mode (`crates/uplink-agent/src/secure_dir.rs:32`) | restricted to SYSTEM/Administrators (Windows) and `0700` (Unix); packaging lags, see M1 |
| B7 | Agent binary/bytecode integrity | local administrator / service manager | embedded eBPF object, PawnIO driver signature, quoted service ImagePath | holds except the eBPF env override, see M2 |
| B8 | UI decisions -> agent | the (unprivileged) UI process | agent re-derives tier and re-authorises every request | holds, see "Verified clean" |
| B9 | Agent -> release host (manifest + package download) | the release server and the network path; no IPC caller chooses the destination | compile-time `MANIFEST_URL`, HTTPS only, asset URL must equal `<RELEASE_BASE_URL>v<V>/downloads/<asset>` (`crates/uplink-agent/src/updates/checker.rs`) | added 2026-09-21, see "In-app updates" |
| B10 | Release package -> code the agent runs as SYSTEM / root | whoever can publish a release | sha256 + minisign against the embedded key `packaging/updater/updater.pub` (`updates/verify.rs`), signed file name must name the expected asset | added 2026-09-21, see "In-app updates" |
| B11 | Windows: verified package -> SYSTEM-launched NSIS installer -> relaunched UI per session | any interactive user (may request the install, item 12-7) | SYSTEM/Administrators-only staging dir, locked handle + re-hash before launch, UI relaunch only as the recorded session's own user (`updates/install_windows.rs`, `updates/relaunch_windows.rs`) | added 2026-09-21, see "In-app updates" |
| B12 | Linux: agent account -> root update helper | the `arcane-uplink` service account | polkit rule scoped to start of one unit, helper re-verifies everything it installs (`updates/install_linux.rs`, `dist/linux/50-arcane-uplink.rules`) | added 2026-09-21; fails closed on Ubuntu 22.04, see "In-app updates" |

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

Status: **resolved 2026-09-15** (item 4-5, reachability enforcement added with F3). The user chose the second option on
2026-09-15: `Configure` still admits an interactive token on Windows, but the egress-capable
subset additionally requires an elevated administrator (or SYSTEM) token. The decision is
declarative, not scattered `if`s - `ConsentClass`, `ConsentPolicy::TABLE` and `ConsentGate` in
`crates/uplink-agent/src/authz.rs`, with `ConsentClassified::command_name` an exhaustive match
(a new variant is a compile error) and any unclassified command defaulting to `Egress`, so a new
sending command fails closed. `UpsertChannel` is refined by channel kind, since a desktop-toast
channel has no remote destination. Linux is unchanged: `Configure` already requires polkit
`auth_admin` per request.

Enforced at all three `Configure` boundaries: `AlertsService::handle`
(`crates/uplink-agent/src/alerts/service.rs:516`), `AgentPillarService::handle`
(`crates/uplink-agent/src/agent_pillar.rs:170`) and `ReachabilityBackend::handle`
(`crates/uplink-collectors/src/reachability/service.rs:621`) - so the whole classified
egress-capable set is gated: `SetChannelSecret`, `TestChannel`, remote-kind `UpsertChannel`,
`SetLocalApi`, `RotateLocalApiToken`, and reachability `UpsertTarget`/`RunNow`. The class and the
platform rule are defined once, in `crates/uplink-collectors/src/reachability/consent.rs`, with
`authz.rs` re-exporting `ConsentClass` and delegating `ConsentGate::check` to it, so the two
pillars cannot drift (`authz::tests::reachability_classification_has_one_source`).

What this does *not* claim: the elevation requirement is a Windows-only second gate. On Linux
`ConsentGate::check` allows unconditionally by design, because `Configure` already cost a polkit
`auth_admin` check for the same command - the asymmetry F4 reported is closed by raising Windows,
not by adding a second Linux prompt. A caller with no peer credentials (`peer: None`, i.e. an
in-process backend) is refused for `Egress`.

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

### M4 (medium, defence in depth) Webview CSP is disabled

`"csp": null` (`ui/src-tauri/tauri.conf.json:26`). The UI renders agent-sourced strings that
originate from untrusted sources - process names and paths, package metadata, rDNS names, AS names,
alert summaries, and error `message`/`reason` strings. No `dangerouslySetInnerHTML` or `innerHTML`
sink exists today (verified by grep across `ui/src`), and React escapes by default, so there is no
XSS today; but with no CSP, a single future raw-HTML or markdown sink turns an attacker-chosen
process name or DNS record into script execution inside the Tauri webview, which holds IPC
capabilities (`ui/src-tauri/capabilities/default.json`).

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
`/DEPENDENTLOADFLAG` linker flag is set (grep across `crates`, `ui/src-tauri`, `packaging`,
`.cargo/config.toml`: no hits). Mitigations already in place: the service ImagePath is quoted and
escaped by `windows-service` 0.8.1 (`windows-service-0.8.1/src/service.rs:460`), the install
directory is `%ProgramFiles%` under a perMachine NSIS install
(`ui/src-tauri/tauri.windows.conf.json`), and `ProgramData\ArcaneUplink` is not writable by standard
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
| `Configure(SetSettings)` with `auto_update: false` | `Configure` | none | local setting |
| `Configure(SetSettings)` with `auto_update: true` | `Configure` | elevated token (`ConsentPolicy::update_settings_class`) | enables unattended SYSTEM installs, a standing machine-wide policy |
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
authorizer. Widget windows cannot reach it: they are granted no pillar command at all
(`ui/src-tauri/tests/command_acl.rs::widget_windows_cannot_reach_any_updates_command_path`) and
`guard_caller` refuses `Configure` from widget labels at runtime.

Linux is unchanged in strength: `Configure` requires polkit `dev.arcaneuplink.configure`, whose
default is `auth_admin`, the same default as `dev.arcaneuplink.act`.

Residual effects an unelevated Windows user can now cause, all accepted:

- restarting the agent and briefly closing the UI in every session (it is relaunched as each
  session's own user) to move to the newer signed release an administrator would install anyway;
- repeated downloads (up to 512 MiB each, one at a time) by retrying a failing install, from the
  fixed release host only.

`SetSettings` enabling `auto_update` keeps its elevation. A manual install is attended, one-off and
pinned; enabling auto-update is a standing machine-wide policy that lets SYSTEM install without
anyone present, including on a shared or multi-user host, so it is worth one elevation. It is not
what keeps the install safe - the pinning and signature are - which is why the manual install does
not need it. Turning auto-update off stays unprompted (the fail-safe direction).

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
runs in a digest-pinned image on a fresh `general` container, fetches a lockfile-pinned tauri CLI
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
  `hooks.nsh` dialogs carry `/SD` so a silent SYSTEM run can never block on an invisible session-0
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
elevation), `tests/act_tier_surface.rs` (no `Act` namespace anywhere, `updates` included),
`authz::tests` (classification table, `TierGate`), `ui/src-tauri/tests/command_acl.rs` and
`ipc/pillars/router.rs` tests (widget windows), plus the per-item suites from items 12-1 to 12-7.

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
  `transport/windows.rs:596`, `transport/unix.rs:216`, `ui/src-tauri/src/ipc/mod.rs:83`).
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
  guard (`ui/src-tauri/src/ipc/pillars/router.rs:66`, `:152`, `:172`); the agent independently
  decodes, re-derives the tier and re-authorises every request and subscription
  (`dispatch.rs:241`). The degraded fallback runs unprivileged collectors in the UI process and
  serves reads only, with no persistence (`ui/src-tauri/src/ipc/pillars/fallback.rs:1`).
- **Secrets over IPC.** `Secret`'s `Debug` is redacted (`crates/uplink-proto/src/alerts.rs:270`),
  `ChannelView` reports only `secret_set` (`alerts.rs:262`, `alerts/service.rs:194`), `ChannelConfig`
  has no secret-carrying field, and the single secret-adjacent log site logs the channel id and the
  error, not the value (`alerts/service.rs:304`). The only leak path is F1's error strings. (Later
  superseded: `ChannelConfig` did carry access-granting fields, see F6.)
- **PawnIO IOCTL path.** Register addresses are fixed constants on the upstream module's read
  allow-list (`crates/uplink-collectors/src/resources/windows/pawnio/intel.rs:14`, `amd.rs:14`); the
  function name is length/ASCII/NUL validated and the module blob size-bounded before any
  `DeviceIoControl` (`pawnio/device.rs:42`, `:86`); module blobs are signature-verified by the
  driver, are never downloaded (`pawnio/detect.rs:1`), and live under the protected ProgramData tree
  where standard users cannot write (`pawnio/detect.rs:28`, `secure_dir.rs:32`).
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
