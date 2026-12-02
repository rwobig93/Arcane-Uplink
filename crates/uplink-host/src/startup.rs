//! Pure startup and tray decisions, kept free of any windowing or tray
//! crate so they are provable without a GUI runtime.
//!
//! **Tray availability is a platform fact.** On Windows and KDE Plasma tray
//! creation and visibility are reliable. On GNOME Wayland the shell has no
//! StatusNotifierItem host unless the user installed the AppIndicator
//! extension, so a tray icon can be created while nothing is ever visible.
//! Close-to-tray therefore defaults to disabled and every decision here
//! fails safe: hiding the window is only honoured while a tray icon was
//! actually created, so the user is never trapped without a window.

/// A user's close-to-tray preference is only ever honoured while a tray
/// icon was actually created.
pub fn effective_close_to_tray(user_enabled: bool, tray_created: bool) -> bool {
    user_enabled && tray_created
}

/// Whether the main window should be shown at startup, given the persisted
/// "stay hidden across this relaunch" flag written before an update exit and
/// whether a tray icon was actually created this launch.
///
/// Staying hidden requires both the flag and a working tray, so a tray icon
/// that failed to create - or a missing or corrupt `tray.json`, which reads
/// as a default `false` flag - can never leave the user with no way to
/// reach a window that starts hidden.
pub fn should_show_main_window_at_startup(stay_hidden: bool, tray_created: bool) -> bool {
    !(stay_hidden && tray_created)
}

/// The value the close guard must already hold when the event loop starts:
/// the saved preference vetoed against tray availability, never a
/// hard-coded default waiting to be corrected later by the frontend.
pub fn startup_close_to_tray(saved_preference: bool, tray_created: bool) -> bool {
    effective_close_to_tray(saved_preference, tray_created)
}

/// Mouse button of a tray icon click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayButton {
    Left,
    Right,
    Middle,
    Other,
}

/// Press state of a tray icon click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayButtonState {
    Up,
    Down,
}

/// What a tray icon click should do, decided by [`dispatch_tray_click`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayClickAction {
    /// Show (or re-focus) and focus the main window.
    ShowAndFocus,
    /// Open the tray context menu at the icon (right button release).
    ShowMenu,
    /// Take no action: this button/state pair is never acted on.
    Delegate,
}

/// Decides the action for one tray icon click.
///
/// Matches on button-up, not button-down, so a click that starts on the
/// icon and is dragged off before release never shows the window.
///
/// Left-click always shows and focuses, even when the main window is
/// already visible, mirroring the "Show" menu item; it deliberately does
/// not toggle back to hidden, so a habitual double-click stays idempotent.
/// A right-button release opens the tray menu; every other button and state delegates.
pub fn dispatch_tray_click(
    button: TrayButton,
    button_state: TrayButtonState,
    _main_window_visible: bool,
) -> TrayClickAction {
    match (button, button_state) {
        (TrayButton::Left, TrayButtonState::Up) => TrayClickAction::ShowAndFocus,
        (TrayButton::Right, TrayButtonState::Up) => TrayClickAction::ShowMenu,
        _ => TrayClickAction::Delegate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tray_settings::tests::scratch_dir;
    use crate::tray_settings::TraySettingsStore;

    /// The guard used to start from a hard-coded `false` and wait for the
    /// frontend to push the real value over IPC. A close arriving before
    /// that push was not intercepted, so the main window was destroyed and
    /// the whole app quit. The value the guard starts with must come from
    /// the saved preference.
    #[test]
    fn the_close_guard_starts_from_the_saved_preference_not_a_default() {
        let dir = scratch_dir("startup-preference");

        TraySettingsStore::in_dir(&dir).set_requested(true);

        let next_launch = TraySettingsStore::in_dir(&dir);
        assert!(
            startup_close_to_tray(next_launch.requested(), true),
            "close-to-tray was saved as on, so the guard must already be armed \
             at startup - starting from a default and waiting for the frontend \
             is the stale-value race that quit the whole app"
        );

        let never_enabled = TraySettingsStore::in_dir(&scratch_dir("startup-default"));
        assert!(!startup_close_to_tray(never_enabled.requested(), true));
    }

    #[test]
    fn a_saved_preference_is_still_vetoed_when_no_tray_was_created() {
        let dir = scratch_dir("startup-no-tray");
        TraySettingsStore::in_dir(&dir).set_requested(true);
        let store = TraySettingsStore::in_dir(&dir);

        assert!(!startup_close_to_tray(store.requested(), false));
        // The veto must not be written back - the preference survives a
        // launch on a machine where tray creation failed.
        assert!(TraySettingsStore::in_dir(&dir).requested());
    }

    #[test]
    fn close_to_tray_is_vetoed_without_a_created_tray() {
        assert!(!effective_close_to_tray(true, false));
        assert!(effective_close_to_tray(true, true));
        assert!(!effective_close_to_tray(false, true));
        assert!(!effective_close_to_tray(false, false));
    }

    /// The main window stays hidden across an update relaunch only when both
    /// the persisted flag says so and a tray icon exists to bring it back.
    #[test]
    fn main_window_only_stays_hidden_when_both_the_flag_and_a_tray_icon_are_present() {
        assert!(!should_show_main_window_at_startup(true, true));
        assert!(
            should_show_main_window_at_startup(true, false),
            "no tray icon means no way back - must show even though the flag says stay hidden"
        );
        assert!(
            should_show_main_window_at_startup(false, true),
            "ordinary startup: nothing was recorded, so the window shows"
        );
        assert!(
            should_show_main_window_at_startup(false, false),
            "no flag and no tray: still shows"
        );
    }

    #[test]
    fn left_click_up_shows_and_focuses() {
        assert_eq!(
            dispatch_tray_click(TrayButton::Left, TrayButtonState::Up, false),
            TrayClickAction::ShowAndFocus
        );
    }

    #[test]
    fn left_click_down_does_nothing() {
        assert_eq!(
            dispatch_tray_click(TrayButton::Left, TrayButtonState::Down, false),
            TrayClickAction::Delegate
        );
    }

    #[test]
    fn right_button_release_opens_the_menu_and_press_is_ignored() {
        assert_eq!(
            dispatch_tray_click(TrayButton::Right, TrayButtonState::Up, false),
            TrayClickAction::ShowMenu
        );
        assert_eq!(
            dispatch_tray_click(TrayButton::Right, TrayButtonState::Down, false),
            TrayClickAction::Delegate
        );
    }

    /// A left-click while the main window is already shown still shows and
    /// focuses - it never toggles back to hidden.
    #[test]
    fn left_click_up_is_idempotent_when_the_window_is_already_visible() {
        assert_eq!(
            dispatch_tray_click(TrayButton::Left, TrayButtonState::Up, true),
            TrayClickAction::ShowAndFocus
        );
    }

    #[test]
    fn middle_click_does_nothing() {
        assert_eq!(
            dispatch_tray_click(TrayButton::Middle, TrayButtonState::Up, false),
            TrayClickAction::Delegate
        );
        assert_eq!(
            dispatch_tray_click(TrayButton::Middle, TrayButtonState::Down, false),
            TrayClickAction::Delegate
        );
    }
}
