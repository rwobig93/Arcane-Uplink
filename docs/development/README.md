# Development docs

Audience: developers who build, test, change or release Arcane Uplink.

Source, merge requests and pipelines live on [GitLab](https://gitlab.wobig.tech/applications/arcane-uplink). Releases, issues and feature requests live on [GitHub](https://github.com/rwobig93/Arcane-Uplink), a read-only mirror: send merge requests to GitLab, because pull requests on the mirror are not merged.

| Page | Audience and purpose |
|---|---|
| [Quick start](quick-start.md) | New contributors: clone, build, run the agent and the app, data and log locations, diagnostic environment variables |
| [Building](building.md) | Developers and release engineers: development and release builds, release guards, Linux build packages, refreshing the CI image |
| [Testing](testing.md) | Contributors before a commit: lint, tests, the rustc crash workaround, `verify` modes, Pester, documentation checks and screenshot capture |
| [Logging](logging.md) | Developers adding log lines: the level contract, what must never be logged, log files and their caps |
| [Release cut runbook](release-cut.md) | Maintainers publishing a release: the `Release-As` merge, pipeline watch list, post-release checks, signing variables, live checks |
| [UI text style](ui-text-style.md) | Anyone writing text the user reads |
| [Architecture overview](../architecture/overview.md) | Developers new to the code: processes, crates, data flow, privilege model, where to add things |
| [Contracts](../architecture/contracts.md) | Contributors changing shared types or file ownership: the frozen contracts and append-only rules |
| [Protocol versions](../architecture/protocol-versions.md) | Developers changing wire types or the handshake |
| [Security docs](../security/README.md) | Developers changing authorisation or privileged operations |
| [Performance budgets](../performance/budget-verification.md) | Maintainers checking performance, with the harness in [`scripts/perf`](../../scripts/perf/README.md) |
| [CONTRIBUTING](../../CONTRIBUTING.md) | Everyone: parallel-work rules, Conventional Commits, CI and the full command table |
| Packaging | [Windows](../../packaging/windows/README.md), [Linux](../../packaging/linux/README.md), [updater](../../packaging/updater/README.md) |
