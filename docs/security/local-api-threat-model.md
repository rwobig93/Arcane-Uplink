# Local REST API - threat model

Audience: maintainers changing the local API, and anyone deciding whether to enable it.

Scope: the optional local read-only REST API (`crates/uplink-agent/src/local_api/`). It is **disabled by default** and must
stay disabled in every packaged default profile.

The API serves `GET /v1/health` and `GET /v1/<resource>` for the Read-tier resources `ReadSource::resources` lists
(`crates/uplink-agent/src/runtime/read_source.rs`); every other path is `404`. The `alerts` pillar and the `actions` pillar are deliberately not exposed.

Companion document to `docs/security/privilege-boundary-review.md`, which
covers the IPC surface and the outbound service checks.

## What is being protected

The agent runs privileged - LocalSystem on Windows, a unit with
`CAP_NET_RAW`/`CAP_NET_ADMIN` on Linux. It holds inventory, network activity,
reachability history and alert state for the whole machine. The IPC surface
already gates that behind peer authentication and permission tiers. This API
is a second door into the same data, so it is deliberately the narrowest door
the feature can have: read-only, loopback-only, token-authenticated, rate
limited, off unless switched on

## Trust boundary

| Outside | Inside |
| --- | --- |
| Any local process that can open a TCP connection to `127.0.0.1` | The agent process and its data |

Anything that reaches the port is untrusted until it presents the bearer
token. Unlike the IPC transport, TCP on loopback carries **no peer identity**:
the agent cannot tell which local user or process connected. The token is
therefore the only authenticator, which is why the API is read-only - a
surface that cannot prove *who* is calling must not be able to change
anything

## Threats and mitigations

| # | Threat | Mitigation |
| --- | --- | --- |
| T1 | A remote host reaches the API | Bind is hardcoded to `127.0.0.1`; the bind address is not configurable, which is how such surfaces end up on `0.0.0.0`. Connections whose peer is not loopback are dropped before parsing |
| T2 | A local unprivileged process reads privileged data | A bearer token of at least 32 characters is required on every request; `LocalApi::new` refuses to start with a shorter one. The token is stored with the same protection as notifier secrets (OS keyring; `0600` file under the agent root on headless Linux - see `crates/uplink-agent/src/alerts/secrets.rs`) |
| T3 | A web page in the user's browser calls the API (CSRF / DNS rebinding) | Any request carrying an `Origin` header is refused with `403`. No `Access-Control-Allow-*` header is ever emitted, so a browser cannot read a reply even if one were produced. Requests are `GET`-only, so there is nothing for a form post to trigger |
| T4 | The API is used to change system state | There are no mutating routes, and every method other than `GET`/`HEAD` is refused with `405`. The `ReadSource` trait exposes only `get`, so no implementation can add actuation. Monitoring and alerting is the entire scope (decision 2026-09-13); actuation belongs to the Act-tier `actions` pillar over IPC, which has real peer authorisation and is not reachable from this API |
| T5 | Denial of service against the privileged process | Fixed-window rate limit of 20 requests per second; requests are capped at 8 KiB and the connection is dropped past that; every response sets `Connection: close`. Each connection is served on its own task (at most 16 at once) and a peer that stalls for 5 seconds between reads is dropped, as is any request that takes longer than 10 seconds from its first read to the end of the reply, so an idle or slow connection cannot block other clients or hold the listener |
| T6 | Token leaks through logs or responses | The token is never included in a response body or an error message, and error bodies are fixed strings rather than echoes of the request |
| T7 | Response contents are misinterpreted by a browser | `Content-Type: application/json`, `X-Content-Type-Options: nosniff` and `Cache-Control: no-store` on every response |

## Residual risks

- **No peer identity.** Any local process that obtains the token has the same
  read access as the UI. On a single-user desktop this is roughly the existing
  trust level; on a shared or multi-user host, leave the API disabled
- **Token at rest on headless Linux.** The fallback file store is protected by
  filesystem permissions (`0600`, service-account owned), not encryption -
  the same trust boundary as the SQLite database and agent config
- **Plaintext on loopback.** Traffic is not TLS-protected. Loopback traffic is
  not routed off-host, but a local process with packet-capture privileges
  could observe it - such a process is already above this boundary

## Rules for future changes

1. Never add a route that changes state. If actuation is ever needed, it goes
   through an Act-tier IPC command, not this port
2. Never make the bind address configurable
3. Never emit a CORS header
4. Never enable the API in a default or packaged profile
5. Any new resource must expose Read-tier data only, and must not include
   secrets, full URLs with query strings, or raw response bodies captured by
   service checks
