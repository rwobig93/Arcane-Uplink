# Logging

Audience: developers adding or reviewing log lines.

## Level contract

| Level | Use it for | Examples |
|---|---|---|
| `error` | Something needs attention and a feature is not working | A collector becomes unavailable, the store cannot be opened |
| `warn` | Degraded but still working | A channel cannot deliver, a source falls back, a file was reset to defaults |
| `info` | Lifecycle: start, stop, update, configuration change. At most a few lines per minute | Service started, collector health changed, update installed |
| `debug` / `trace` | Diagnosis only. Off by default, enabled with **Settings > Service > Logging detail** | Per-request detail, rejected input |

Rules:

- Log state changes, not states. A condition that stays true is logged once when it starts and once when it ends, never on every tick.
- Nothing proportional to running time at `info` or above, and nothing per frame in the app.
- Never log secrets: channel URLs, ntfy topics, access tokens, SMTP credentials. Log the channel id and the error kind instead. `crates/uplink-agent/src/alerts/notify/log_secrets.rs` fails when a delivery failure leaks a sentinel secret at `info` or `debug`.
- Use `tracing` macros in library and service code. `println!`/`eprintln!` is only for command-line output (usage, install and uninstall progress) and for failures before logging exists. The app host writes to `uplink-ui.log` with `host_log!`.

## Files, defaults and caps

| Log | Default level | Rotation and cap |
|---|---|---|
| Service log (`uplink-agent.<date>.log`) | `info` | One file per day, the newest 14 are kept |
| App log (`uplink-ui.log`) | Lifecycle lines only | Rolls to `uplink-ui.log.1` at 1 MiB, so at most 2 MiB |
| Fatal startup log (`uplink-agent-fatal.log`) | Failures that stop the service from starting | Restarted once it passes 256 KiB |

Locations are listed in [troubleshooting](../user/troubleshooting.md#where-files-are). Development builds write their per-user logs to `ArcaneUplink-Dev` (`arcane-uplink-dev` on Linux) instead, so they never mix with an installed app's.
