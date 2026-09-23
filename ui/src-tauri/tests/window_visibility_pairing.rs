//! Item 13-4: `tauri.conf.json`'s main window starts `visible: false` so it
//! never paints before `reveal_main_window_unless_staying_hidden` (`lib.rs`)
//! decides whether to show it. Those two facts - the config bit and the one
//! call site - only work as a pair. Every other test in this crate can stay
//! green if either half is removed on its own: `visible: false` flipping
//! back to `true` means Tauri shows the window immediately, before the
//! "stay hidden across an update relaunch" decision runs, so a relaunch that
//! should stay hidden flashes visible first; deleting the call site instead
//! leaves the window permanently invisible, since nothing else ever shows
//! it.
//!
//! No Tauri runtime is spun up here - there is no seam that lets a test
//! observe "was the window ever shown" without one. This instead pairs the
//! static config bit with the exact call by name, which is the same
//! source-string technique already used in this crate by
//! `command_acl.rs`'s `build_rs_declares_the_app_manifest` and
//! `the_declared_command_list_matches_generate_handler`. Referencing the
//! exact function name means a rename (not just a deletion) is caught too.

const LIB_RS: &str = include_str!("../src/lib.rs");
const TAURI_CONF: &str = include_str!("../tauri.conf.json");

/// Revert check performed by hand while writing this test: with the
/// `reveal_main_window_unless_staying_hidden(app);` line removed from
/// `lib.rs`'s `setup` hook, `setup_calls_the_function_that_reveals_the_main_window`
/// failed with the message below; restoring the line brought the suite back
/// to green. Not re-run automatically - deleting the call site is exactly
/// what this test exists to catch if a future edit does it for real.
#[test]
fn the_main_window_starts_hidden_in_config() {
    let conf: serde_json::Value =
        serde_json::from_str(TAURI_CONF).expect("tauri.conf.json must be valid JSON");
    let windows = conf["app"]["windows"]
        .as_array()
        .expect("tauri.conf.json must declare app.windows as an array");
    let main = windows
        .iter()
        .find(|window| window["label"] == "main")
        .expect("tauri.conf.json must declare a window labelled \"main\"");
    assert_eq!(
        main["visible"],
        serde_json::Value::Bool(false),
        "the main window must keep `visible: false` in tauri.conf.json - \
         `reveal_main_window_unless_staying_hidden` (lib.rs) is what actually \
         shows it once startup has decided whether to stay hidden across an \
         update relaunch (item 13-4); flipping this back to `true` makes \
         Tauri show the window itself before that decision runs, so a \
         relaunch that should stay hidden flashes visible first"
    );
}

#[test]
fn setup_calls_the_function_that_reveals_the_main_window() {
    assert!(
        LIB_RS.contains("reveal_main_window_unless_staying_hidden(app)"),
        "lib.rs's `setup` hook must still call \
         `reveal_main_window_unless_staying_hidden(app)` - tauri.conf.json's \
         main window starts `visible: false` (item 13-4), so without this \
         call nothing ever shows it and the app is permanently invisible. \
         If the function was renamed, update this string to match."
    );
}
