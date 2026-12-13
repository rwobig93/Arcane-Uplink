# Released widget and tray fixtures

Audience: developers changing `crates/uplink-host/src/widgets/config.rs` or `crates/uplink-host/src/tray_settings.rs`.

Each file is a `widgets.json` or `tray.json` in the shape the released app of that tag writes. The tests next to the code load each one, check that nothing is lost, save it again and compare, and check that loading a file from a newer build leaves it untouched on disk.

| File | Release | Shape |
|---|---|---|
| `widgets-v0.1.0.json` | 0.1.0 | `version` 1: `window`, `alwaysOnTop` and `onDesktop` modes |
| `widgets-v0.5.0.json` | 0.5.0 | `version` 2: adds the `dock` mode and `monitor` |
| `tray-v0.5.0.json` | 0.5.0 | `version` 1; 0.1.0 wrote the same shape |

Field names come from the structs at each tag (`git show <tag>:crates/uplink-host/src/widgets/config.rs`). Existing fixtures never change.
