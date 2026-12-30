# Security documentation

Audience: maintainers and contributors who work on authorisation, the agent's privileged operations or the update path, and anyone assessing the design.

## Reporting a vulnerability

Report privately by email to `security@wobigtech.net`; do not open a public issue. Response targets and scope are in [SECURITY.md](../../SECURITY.md).

## Documents

| Document | Read it when |
|---|---|
| [Privilege boundary review](privilege-boundary-review.md) | You change code that crosses a trust boundary (IPC, tiers, consent classes, updates, helpers, drivers) or want the reasoning behind one. Start with its trust boundary table (B1 to B23), then the findings status table |
| [Local API threat model](local-api-threat-model.md) | You change or enable the optional loopback REST API |
| [Architecture overview](../architecture/overview.md) | You need the process and privilege picture before reading the review |
| [Protocol versions](../architecture/protocol-versions.md) | You change the handshake or wire types |

## Rules the review establishes

- The agent re-derives the caller's tier and consent class on every request; nothing the app says about itself is trusted
- Secrets and anything that grants access are write-only over IPC and the local API
- An elevated process that reads a request file validates it completely before acting, and a request can run once
- A new boundary gets a numbered row in the trust boundary table and a section naming who is on the low side, what enforces the line and what risk is accepted
