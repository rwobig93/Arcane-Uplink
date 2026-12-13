# Security policy

Audience: anyone who found a security problem in Arcane Uplink.

## Report a vulnerability

Email `security@wobigtech.net`. Do not open a public issue or merge request for a vulnerability.

Include:

- the Arcane Uplink version (Settings > About) and your operating system
- what you did, what you expected and what happened
- whether the problem needs an administrator, any local user or a remote caller
- a proof of concept or log excerpt if you have one

## What to expect

- You get an acknowledgement within 7 days
- You get a first assessment, including whether we treat it as a vulnerability, within 14 days
- We fix confirmed vulnerabilities in the next release and tell you when it ships. Severe problems are fixed first, and we say so in the release notes when a fix changes behaviour
- We credit you in the release notes if you want that

These are targets for a small project, not a service-level agreement.

## Supported versions

The latest release receives security fixes. Arcane Uplink updates itself from signed releases, so older versions are expected to update rather than be patched.

## Scope

In scope: the agent, the desktop app, the installers and the update path. The [privilege boundary review](docs/security/privilege-boundary-review.md) lists the trust boundaries, the findings already fixed and the limitations we accept, so check it before reporting. The [local API threat model](docs/security/local-api-threat-model.md) covers the optional REST API.

Windows installers are not code signed, so SmartScreen and UAC show "Unknown publisher". That is a documented limitation, not a vulnerability: see [packaging/windows/README.md](packaging/windows/README.md).
