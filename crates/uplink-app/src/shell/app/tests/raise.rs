//! Showing the main window while it is already open. Only the desktop can raise it on native
//! Wayland, so the shell has it activated, replaces it or leaves it alone.

use iced::window::raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle,
};

use super::no_window::{first_poll, tray_works, EventLoop, ELSEWHERE, WAYLAND};
use super::windows::{Place, Reveal};
use super::*;

fn token() -> ActivationToken {
    ActivationToken::new("kwin-1".to_owned()).unwrap()
}

fn click(token: Option<ActivationToken>) -> Message {
    Message::Tray(tray::Message::left_click(token))
}

/// An app on Wayland whose window has been open for a while.
fn open_for_a_while(runtime: &tokio::runtime::Runtime) -> EventLoop<'_> {
    let mut shell = EventLoop::start(runtime, &[], WAYLAND, tray_works);
    shell.assert_main_is_open_and_shown();
    age(&mut shell);
    shell.callbacks.clear();
    shell
}

fn age(shell: &mut EventLoop<'_>) {
    let opened_at = shell.app.main_focus.opened_at.expect("the window is open");
    shell.app.main_focus.opened_at = opened_at.checked_sub(Duration::from_secs(60));
}

fn focus(shell: &mut EventLoop<'_>, focused: bool) {
    let window = shell.app.main;
    shell.send(Message::MainFocus { window, focused });
}

#[test]
fn the_way_to_show_the_window_fits_its_place_the_token_and_the_session() {
    let places = [
        Place::Closed,
        Place::Opening,
        Place::Focused,
        Place::Unfocused,
    ];
    for place in places {
        for sent in [None, Some(token())] {
            let elsewhere = if place == Place::Closed {
                Reveal::Open
            } else {
                Reveal::Raise
            };
            assert_eq!(Reveal::choose(ELSEWHERE, place, sent), elsewhere);
        }
    }
    let wayland = |place, token| Reveal::choose(WAYLAND, place, token);
    assert_eq!(wayland(Place::Closed, None), Reveal::Open);
    assert_eq!(wayland(Place::Closed, Some(token())), Reveal::Open);
    assert_eq!(wayland(Place::Opening, None), Reveal::Nothing);
    assert_eq!(
        wayland(Place::Opening, Some(token())),
        Reveal::Activate(token())
    );
    assert_eq!(wayland(Place::Focused, None), Reveal::Nothing);
    assert_eq!(wayland(Place::Focused, Some(token())), Reveal::Nothing);
    assert_eq!(wayland(Place::Unfocused, None), Reveal::Replace);
    assert_eq!(
        wayland(Place::Unfocused, Some(token())),
        Reveal::Activate(token())
    );
}

#[test]
fn a_click_without_a_token_replaces_an_unfocused_window_once() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut shell = open_for_a_while(&runtime);
    let first = shell.app.main;
    focus(&mut shell, true);
    focus(&mut shell, false);

    shell.send(click(None));
    shell.assert_main_is_open_and_shown();
    let second = shell.app.main;
    assert_ne!(second, first);
    assert_eq!(shell.opened, [first, second]);
    assert_eq!(shell.open.len(), 1, "the old window is closed");

    // The new window has not reported the focus yet.
    shell.send(click(None));
    assert_eq!(shell.opened.len(), 2);

    // The old window's late events say nothing about the new one.
    shell.send(Message::MainFocus {
        window: first,
        focused: true,
    });
    age(&mut shell);
    shell.send(click(None));
    assert_eq!(shell.opened.len(), 3);
}

#[test]
fn a_click_does_not_wait_for_a_window_that_may_not_be_painted() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut shell = open_for_a_while(&runtime);
    let _guard = runtime.enter();
    focus(&mut shell, true);
    assert!(first_poll(&mut shell.app, click(None)).is_ready());
    focus(&mut shell, false);
    assert!(first_poll(&mut shell.app, click(None)).is_pending());
    assert!(first_poll(&mut shell.app, click(Some(token()))).is_pending());

    shell.app.session.hide = ELSEWHERE;
    assert!(first_poll(&mut shell.app, click(None)).is_ready());
}

#[test]
fn a_focused_window_is_left_alone() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut shell = open_for_a_while(&runtime);
    focus(&mut shell, true);
    shell.send(click(None));
    shell.send(click(Some(token())));
    shell.assert_main_is_open_and_shown();
    assert_eq!(shell.opened.len(), 1);
    assert!(shell.callbacks.is_empty());
}

#[test]
fn a_token_is_used_on_the_open_window_and_only_for_its_own_click() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut shell = open_for_a_while(&runtime);
    let main = shell.app.main;
    shell.send(click(Some(token())));
    assert_eq!(shell.callbacks, [main]);
    assert_eq!(shell.opened.len(), 1);

    shell.send(click(None));
    assert_eq!(shell.opened.len(), 2, "the next click has no token");
}

/// A window whose compositor cannot be asked for anything.
struct NoHandles;

impl HasWindowHandle for NoHandles {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        Err(HandleError::Unavailable)
    }
}

impl HasDisplayHandle for NoHandles {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Err(HandleError::Unavailable)
    }
}

#[test]
fn a_window_that_cannot_be_activated_is_replaced_once() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut shell = open_for_a_while(&runtime);
    shell.on_callback = Some(|callback| callback(&NoHandles));
    let first = shell.app.main;
    shell.send(click(Some(token())));
    shell.assert_main_is_open_and_shown();
    assert_eq!(shell.opened, [first, shell.app.main]);

    age(&mut shell);
    shell.send(Message::MainNotRaised(first));
    assert_eq!(shell.opened.len(), 2, "that window is gone already");
}

#[test]
fn hiding_the_window_meanwhile_wins_over_raising_it() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut shell = open_for_a_while(&runtime);
    let main = shell.app.main;
    shell.send(Message::HideMain);
    shell.send(Message::MainNotRaised(main));
    assert!(shell.open.is_empty());
    assert!(!shell.app.ctx.main_visible);
}
