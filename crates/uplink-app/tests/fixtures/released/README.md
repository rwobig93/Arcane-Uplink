# Released config fixtures

Audience: developers changing `crates/uplink-app/src/config/`.

`ui-<tag>.json` is a `ui.json` in the shape the released app of that tag writes, with every field the release knew present and several changed from their defaults. `tests/config_upgrade.rs` loads each one with the current model and checks that no setting is lost, that saving adds only fields the release did not have, and that a file from a newer build is read but never rewritten by loading it.

| File | Release | Shape |
|---|---|---|
| `ui-v0.1.0.json` | 0.1.0 | `version` 1, the 0.1.0 field set |
| `ui-v0.5.0.json` | 0.5.0 | `version` 1, adds background, fill, tray badge, time, corner and `ui_state` fields |

Field names and enum spellings come from `crates/uplink-app/src/config/model.rs` at each tag (`git show <tag>:crates/uplink-app/src/config/model.rs`). Existing fixtures never change; add one for a new release whose `UiConfig` gained fields.

A newer file loads with the fields this build knows and keeps them; fields it does not know are dropped the next time this build saves a change. Downgrading the app therefore keeps every older setting but loses settings that only the newer version had.
