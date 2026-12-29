use super::*;
use crate::kit::context_menu::MenuItem;

/// 1920x1080 at 100% with a 40 px taskbar at the bottom.
const PRIMARY: WorkArea = WorkArea {
    x: 0,
    y: 0,
    width: 1920,
    height: 1040,
};
/// The same screen at 150%: 2880x1620 with a 60 px taskbar.
const PRIMARY_150: WorkArea = WorkArea {
    x: 0,
    y: 0,
    width: 2880,
    height: 1560,
};
const MENU: (u32, u32) = (240, 300);
const MENU_150: (u32, u32) = (360, 450);

fn tray_icon(x: i32, y: i32, side: u32) -> ScreenRect {
    ScreenRect::new(x, y, side, side)
}

/// The icon sits in the taskbar, below the work area, so the menu's bottom lands on the work
/// area's bottom edge rather than the icon's top.
#[test]
fn a_tray_menu_opens_above_and_left_of_a_bottom_right_icon() {
    let icon = tray_icon(1800, 1044, 32);
    let at = place(
        ScreenPoint::new(1816, 1060),
        Some(icon),
        MENU,
        PRIMARY,
        Prefer::AboveLeft,
    );
    assert_eq!(at, ScreenPoint::new(1816 - 240, 1040 - 300));
}

#[test]
fn an_icon_in_the_overflow_flyout_gets_the_menu_right_above_it() {
    let icon = tray_icon(1700, 900, 32);
    let at = place(
        ScreenPoint::new(1716, 916),
        Some(icon),
        MENU,
        PRIMARY,
        Prefer::AboveLeft,
    );
    assert_eq!(at, ScreenPoint::new(1716 - 240, 900 - 300));
}

#[test]
fn a_tray_menu_scales_with_the_monitor_and_stays_above_the_icon() {
    let icon = tray_icon(2700, 1566, 48);
    let at = place(
        ScreenPoint::new(2724, 1590),
        Some(icon),
        MENU_150,
        PRIMARY_150,
        Prefer::AboveLeft,
    );
    assert_eq!(at, ScreenPoint::new(2724 - 360, 1560 - 450));
}

#[test]
fn a_top_taskbar_flips_the_tray_menu_below_the_icon() {
    let work = WorkArea {
        x: 0,
        y: 40,
        width: 1920,
        height: 1040,
    };
    let icon = tray_icon(1800, 4, 32);
    let at = place(
        ScreenPoint::new(1816, 20),
        Some(icon),
        MENU,
        work,
        Prefer::AboveLeft,
    );
    assert_eq!(at, ScreenPoint::new(1816 - 240, 40));
}

#[test]
fn an_anchor_near_the_left_edge_flips_the_menu_to_the_right() {
    let at = place(
        ScreenPoint::new(30, 1060),
        Some(tray_icon(14, 1044, 32)),
        MENU,
        PRIMARY,
        Prefer::AboveLeft,
    );
    assert_eq!(at, ScreenPoint::new(30, 1040 - 300));
}

#[test]
fn a_cursor_menu_opens_below_right_and_flips_at_the_far_edges() {
    let inside = place(
        ScreenPoint::new(500, 400),
        None,
        MENU,
        PRIMARY,
        Prefer::BelowRight,
    );
    assert_eq!(inside, ScreenPoint::new(500, 400));
    let right = place(
        ScreenPoint::new(1800, 400),
        None,
        MENU,
        PRIMARY,
        Prefer::BelowRight,
    );
    assert_eq!(right, ScreenPoint::new(1800 - 240, 400));
    let bottom = place(
        ScreenPoint::new(500, 1000),
        None,
        MENU,
        PRIMARY,
        Prefer::BelowRight,
    );
    assert_eq!(bottom, ScreenPoint::new(500, 700));
    let corner = place(
        ScreenPoint::new(1900, 1030),
        None,
        MENU,
        PRIMARY,
        Prefer::BelowRight,
    );
    assert_eq!(corner, ScreenPoint::new(1660, 730));
}

#[test]
fn a_menu_that_fits_neither_side_is_clamped_into_the_work_area() {
    let short = WorkArea {
        x: 0,
        y: 0,
        width: 1920,
        height: 400,
    };
    let at = place(
        ScreenPoint::new(500, 200),
        None,
        MENU,
        short,
        Prefer::BelowRight,
    );
    assert_eq!(at, ScreenPoint::new(500, 100));
    let tiny = WorkArea {
        x: 0,
        y: 0,
        width: 200,
        height: 200,
    };
    let pinned = place(
        ScreenPoint::new(100, 100),
        None,
        MENU,
        tiny,
        Prefer::AboveLeft,
    );
    assert_eq!(pinned, ScreenPoint::new(0, 0));
}

#[test]
fn a_monitor_at_negative_coordinates_keeps_the_menu_on_it() {
    let left = WorkArea {
        x: -2880,
        y: -200,
        width: 2880,
        height: 1560,
    };
    let at = place(
        ScreenPoint::new(-2870, 1340),
        None,
        MENU_150,
        left,
        Prefer::AboveLeft,
    );
    assert_eq!(at, ScreenPoint::new(-2870, 1340 - 450));
    let edge = place(
        ScreenPoint::new(-10, -190),
        None,
        MENU_150,
        left,
        Prefer::BelowRight,
    );
    assert_eq!(edge, ScreenPoint::new(-10 - 360, -190));
}

#[test]
fn inline_menus_flip_and_clamp_inside_the_owner() {
    let bounds = Size::new(400.0, 300.0);
    let size = Size::new(240.0, 120.0);
    assert_eq!(
        place_inline(Point::new(20.0, 20.0), size, bounds, Prefer::BelowRight),
        Point::new(20.0, 20.0)
    );
    assert_eq!(
        place_inline(Point::new(380.0, 290.0), size, bounds, Prefer::BelowRight),
        Point::new(140.0, 170.0)
    );
    // Larger than the owner: pinned to its corner, never negative.
    let strip = Size::new(940.0, 48.0);
    assert_eq!(
        place_inline(Point::new(300.0, 20.0), size, strip, Prefer::BelowRight),
        Point::new(300.0, 0.0)
    );
    assert_eq!(
        place_inline(Point::new(8.0, 8.0), size, bounds, Prefer::AboveLeft),
        Point::new(8.0, 8.0)
    );
}

#[test]
fn entity_menus_stay_inside_the_owner_at_all_four_edges() {
    let bounds = Size::new(400.0, 300.0);
    let size = Size::new(240.0, 120.0);
    let inside = |p: Point| {
        p.x >= 0.0
            && p.y >= 0.0
            && p.x + size.width <= bounds.width
            && p.y + size.height <= bounds.height
    };
    for prefer in [Prefer::BelowRight, Prefer::AboveLeft] {
        for at in [
            Point::new(0.0, 150.0),
            Point::new(400.0, 150.0),
            Point::new(200.0, 0.0),
            Point::new(200.0, 300.0),
            Point::new(0.0, 0.0),
            Point::new(400.0, 300.0),
        ] {
            let placed = place_inline(at, size, bounds, prefer);
            assert!(inside(placed), "{at:?} {prefer:?} placed at {placed:?}");
        }
    }
    // Right and bottom edges open toward the free side.
    assert_eq!(
        place_inline(Point::new(400.0, 150.0), size, bounds, Prefer::BelowRight),
        Point::new(160.0, 150.0)
    );
    assert_eq!(
        place_inline(Point::new(200.0, 300.0), size, bounds, Prefer::BelowRight),
        Point::new(160.0, 180.0)
    );
    // Left and top edges stay put.
    assert_eq!(
        place_inline(Point::new(0.0, 0.0), size, bounds, Prefer::BelowRight),
        Point::new(0.0, 0.0)
    );
    // Taller and wider than the owner: pinned to the origin.
    let huge = Size::new(500.0, 400.0);
    assert_eq!(
        place_inline(Point::new(100.0, 100.0), huge, bounds, Prefer::BelowRight),
        Point::new(0.0, 0.0)
    );
}

struct Shell {
    main: window::Id,
    widget: window::Id,
    windows: HashMap<window::Id, WindowKind>,
}

impl Shell {
    fn new() -> Self {
        let main = window::Id::unique();
        let widget = window::Id::unique();
        let windows = HashMap::from([
            (main, WindowKind::Main),
            (widget, WindowKind::Widget("strip".into())),
        ]);
        Self {
            main,
            widget,
            windows,
        }
    }

    fn env(&mut self) -> PopupEnv<'_> {
        PopupEnv {
            main: self.main,
            windows: &mut self.windows,
            transparency: SecondaryTransparency::default(),
            scale: AppScale::default(),
        }
    }

    fn popups(&self) -> usize {
        self.windows
            .values()
            .filter(|kind| **kind == WindowKind::Popup)
            .count()
    }
}

fn menu() -> ContextMenu<Message> {
    ContextMenu::new()
        .header("Stats")
        .item(MenuItem::new("Show", Message::ShowMain))
        .item(MenuItem::new("Off", Message::HideMain).enabled(false))
        .item(MenuItem::new("Hide", Message::HideMain))
}

fn tray_request() -> PopupMessage {
    PopupMessage::Open(Box::new(PopupRequest::new(
        PopupKind::Tray,
        menu(),
        Anchor::Screen {
            point: ScreenPoint::new(1816, 1060),
            avoid: Some(tray_icon(1800, 1044, 32)),
        },
    )))
}

fn widget_request(local: Point) -> PopupMessage {
    PopupMessage::Open(Box::new(PopupRequest::new(
        PopupKind::Widget("strip".into()),
        menu(),
        Anchor::Pointer { local },
    )))
}

/// Opens the tray popup as a placed, shown window and returns its id.
fn open_tray(host: &mut PopupHost, shell: &mut Shell, now: Instant) -> window::Id {
    let _ = host.update_at(tray_request(), shell.env(), now);
    let id = host.window().expect("a popup window");
    let _ = host.update_at(
        PopupMessage::Placed {
            window: id,
            placed: true,
        },
        shell.env(),
        now,
    );
    id
}

#[test]
fn opening_registers_a_popup_window_owned_by_the_main_window() {
    let mut shell = Shell::new();
    let mut host = PopupHost::with_strategy(Strategy::Physical);
    let id = open_tray(&mut host, &mut shell, Instant::now());
    assert_eq!(shell.windows.get(&id), Some(&WindowKind::Popup));
    assert_eq!(host.kind(), Some(&PopupKind::Tray));
    assert_eq!(host.open.as_ref().unwrap().owner, Some(shell.main));
}

#[test]
fn focus_lost_inside_the_grace_period_is_rechecked_not_closed() {
    let mut shell = Shell::new();
    let mut host = PopupHost::with_strategy(Strategy::Physical);
    let start = Instant::now();
    let id = open_tray(&mut host, &mut shell, start);
    let event = PopupMessage::Event(id, PopupEvent::Unfocused);
    let _ = host.update_at(event, shell.env(), start + Duration::from_millis(50));
    assert!(host.is_open());
    let _ = host.update_at(
        PopupMessage::Event(id, PopupEvent::Focused),
        shell.env(),
        start,
    );
    let _ = host.update_at(PopupMessage::FocusCheck(id), shell.env(), start);
    assert!(host.is_open(), "focus came back");
    let _ = host.update_at(
        PopupMessage::Event(id, PopupEvent::Unfocused),
        shell.env(),
        start + Duration::from_millis(60),
    );
    let _ = host.update_at(PopupMessage::FocusCheck(id), shell.env(), start);
    assert!(!host.is_open(), "focus stayed away");
}

#[test]
fn focus_lost_after_the_grace_period_closes_and_swallows_the_reopening_click() {
    let mut shell = Shell::new();
    let mut host = PopupHost::with_strategy(Strategy::Physical);
    let start = Instant::now();
    let id = open_tray(&mut host, &mut shell, start);
    let lost = start + Duration::from_secs(2);
    let _ = host.update_at(
        PopupMessage::Event(id, PopupEvent::Unfocused),
        shell.env(),
        lost,
    );
    assert!(!host.is_open());
    let _ = host.update_at(
        tray_request(),
        shell.env(),
        lost + Duration::from_millis(100),
    );
    assert!(
        !host.is_open(),
        "the tray click that took focus toggles the menu closed"
    );
    let _ = host.update_at(tray_request(), shell.env(), lost + Duration::from_secs(1));
    assert!(host.is_open(), "a later click opens it again");
}

#[test]
fn requesting_the_open_tray_menu_again_closes_it() {
    let mut shell = Shell::new();
    let mut host = PopupHost::with_strategy(Strategy::Physical);
    let now = Instant::now();
    let _ = open_tray(&mut host, &mut shell, now);
    let _ = host.update_at(tray_request(), shell.env(), now);
    assert!(!host.is_open());
}

#[test]
fn a_widget_menu_replaces_the_open_one_instead_of_toggling() {
    let mut shell = Shell::new();
    let mut host = PopupHost::with_strategy(Strategy::Inline);
    let now = Instant::now();
    let _ = host.update_at(widget_request(Point::new(10.0, 10.0)), shell.env(), now);
    let _ = host.update_at(widget_request(Point::new(30.0, 12.0)), shell.env(), now);
    let popup = host.open.as_ref().unwrap();
    assert_eq!(
        popup.surface,
        Surface::Inline {
            owner: shell.widget,
            at: Point::new(30.0, 12.0)
        }
    );
}

#[test]
fn selecting_an_enabled_item_closes_the_popup() {
    let mut shell = Shell::new();
    let mut host = PopupHost::with_strategy(Strategy::Physical);
    let now = Instant::now();
    let _ = open_tray(&mut host, &mut shell, now);
    let disabled = PopupMessage::Menu(MenuMessage::Select(2));
    let _ = host.update_at(disabled, shell.env(), now);
    assert!(host.is_open(), "disabled items do nothing");
    let _ = host.update_at(PopupMessage::Menu(MenuMessage::Select(3)), shell.env(), now);
    assert!(!host.is_open());
}

#[test]
fn keys_move_the_highlight_activate_and_dismiss() {
    use iced::keyboard::key::Named;
    let key = |id, named| PopupMessage::Event(id, PopupEvent::Key(Key::Named(named)));
    let mut shell = Shell::new();
    let mut host = PopupHost::with_strategy(Strategy::Physical);
    let now = Instant::now();
    let id = open_tray(&mut host, &mut shell, now);
    let _ = host.update_at(key(id, Named::ArrowDown), shell.env(), now);
    let _ = host.update_at(key(id, Named::ArrowDown), shell.env(), now);
    assert_eq!(host.open.as_ref().unwrap().hovered, Some(3));
    let stray = key(window::Id::unique(), Named::Escape);
    let _ = host.update_at(stray, shell.env(), now);
    assert!(host.is_open(), "keys for other windows are ignored");
    let _ = host.update_at(key(id, Named::Escape), shell.env(), now);
    assert!(!host.is_open());
    let id = open_tray(&mut host, &mut shell, now + Duration::from_secs(1));
    let _ = host.update_at(key(id, Named::ArrowUp), shell.env(), now);
    let _ = host.update_at(key(id, Named::Enter), shell.env(), now);
    assert!(!host.is_open(), "enter runs the highlighted item");
}

#[test]
fn an_entity_menu_opened_from_the_keyboard_highlights_the_first_item_and_restores_focus() {
    use iced::keyboard::key::Named;
    let mut shell = Shell::new();
    let mut host = PopupHost::with_strategy(Strategy::Inline);
    let now = Instant::now();
    let request = PopupRequest::new(
        PopupKind::Entity,
        menu(),
        Anchor::Pointer {
            local: Point::new(10.0, 10.0),
        },
    )
    .from_keyboard(true)
    .restore_focus(Some(iced::widget::Id::new("row")));
    let _ = host.update_at(PopupMessage::Open(Box::new(request)), shell.env(), now);
    assert_eq!(host.kind(), Some(&PopupKind::Entity));
    assert_eq!(host.open.as_ref().unwrap().hovered, Some(1));
    assert_eq!(
        host.open.as_ref().unwrap().owner,
        Some(shell.main),
        "an entity menu belongs to the main window"
    );
    let escape = PopupMessage::Event(shell.main, PopupEvent::Key(Key::Named(Named::Escape)));
    let _ = host.update_at(escape, shell.env(), now);
    assert!(!host.is_open());

    let pointer = PopupRequest::new(
        PopupKind::Entity,
        menu(),
        Anchor::Pointer {
            local: Point::new(10.0, 10.0),
        },
    );
    let _ = host.update_at(PopupMessage::Open(Box::new(pointer)), shell.env(), now);
    assert_eq!(host.open.as_ref().unwrap().hovered, None);
}

#[test]
fn closing_the_owner_or_the_popup_window_clears_the_popup() {
    let mut shell = Shell::new();
    let mut host = PopupHost::with_strategy(Strategy::Inline);
    let now = Instant::now();
    let _ = host.update_at(widget_request(Point::new(10.0, 10.0)), shell.env(), now);
    let _ = host.on_window_closed(shell.main);
    assert!(host.is_open(), "an unrelated window closed");
    let _ = host.on_window_closed(shell.widget);
    assert!(!host.is_open());

    let mut host = PopupHost::with_strategy(Strategy::Physical);
    let id = open_tray(&mut host, &mut shell, now);
    let _ = host.on_window_closed(id);
    assert!(!host.is_open());
}

#[test]
fn failed_placement_falls_back_to_an_inline_menu_at_the_pointer() {
    let mut shell = Shell::new();
    let mut host = PopupHost::with_strategy(Strategy::Physical);
    let now = Instant::now();
    let local = Point::new(40.0, 20.0);
    let _ = host.update_at(widget_request(local), shell.env(), now);
    let id = host.window().unwrap();
    let _ = host.update_at(
        PopupMessage::Placed {
            window: id,
            placed: false,
        },
        shell.env(),
        now,
    );
    assert_eq!(host.window(), None);
    assert_eq!(
        host.open.as_ref().unwrap().surface,
        Surface::Inline {
            owner: shell.widget,
            at: local
        }
    );
}

#[test]
fn logical_placement_opens_a_window_once_the_position_resolves() {
    let mut shell = Shell::new();
    let mut host = PopupHost::with_strategy(Strategy::Logical);
    let now = Instant::now();
    let _ = host.update_at(widget_request(Point::new(5.0, 5.0)), shell.env(), now);
    assert_eq!(host.window(), None);
    assert_eq!(shell.popups(), 0);
    let stale = PopupMessage::Resolved {
        seq: 0,
        at: Some(Point::ORIGIN),
    };
    let _ = host.update_at(stale, shell.env(), now);
    assert_eq!(shell.popups(), 0, "a stale position is ignored");
    let seq = host.open.as_ref().unwrap().seq;
    let resolved = PopupMessage::Resolved {
        seq,
        at: Some(Point::new(205.0, 105.0)),
    };
    let _ = host.update_at(resolved, shell.env(), now);
    assert!(host.window().is_some());
    assert_eq!(shell.popups(), 1);
}

#[test]
fn an_unknown_logical_position_falls_back_inline() {
    let mut shell = Shell::new();
    let mut host = PopupHost::with_strategy(Strategy::Logical);
    let now = Instant::now();
    let _ = host.update_at(widget_request(Point::new(5.0, 5.0)), shell.env(), now);
    let seq = host.open.as_ref().unwrap().seq;
    let _ = host.update_at(PopupMessage::Resolved { seq, at: None }, shell.env(), now);
    assert!(matches!(
        host.open.as_ref().unwrap().surface,
        Surface::Inline { owner, .. } if owner == shell.widget
    ));
}

#[test]
fn an_inline_menu_without_an_owner_or_an_empty_menu_does_not_open() {
    let mut shell = Shell::new();
    let mut host = PopupHost::with_strategy(Strategy::Inline);
    let now = Instant::now();
    let orphan = PopupMessage::Open(Box::new(PopupRequest::new(
        PopupKind::Widget("gone".into()),
        menu(),
        Anchor::Pointer {
            local: Point::ORIGIN,
        },
    )));
    let _ = host.update_at(orphan, shell.env(), now);
    assert!(!host.is_open());
    let empty = PopupMessage::Open(Box::new(PopupRequest::new(
        PopupKind::Tray,
        ContextMenu::new(),
        Anchor::Pointer {
            local: Point::ORIGIN,
        },
    )));
    let _ = host.update_at(empty, shell.env(), now);
    assert!(!host.is_open());
}

#[test]
fn the_inline_scrim_dismisses_the_menu() {
    let mut shell = Shell::new();
    let mut host = PopupHost::with_strategy(Strategy::Inline);
    let now = Instant::now();
    let _ = host.update_at(widget_request(Point::new(10.0, 10.0)), shell.env(), now);
    assert!(host.overlay(shell.widget, Palette::default()).is_some());
    assert!(host.overlay(shell.main, Palette::default()).is_none());
    let _ = host.update_at(PopupMessage::Dismiss, shell.env(), now);
    assert!(!host.is_open());
}

#[test]
fn popup_windows_take_the_secondary_transparency_and_never_blur() {
    for transparent in [true, false] {
        let settings = window_settings(
            Size::new(100.0, 80.0),
            window::Position::Default,
            SecondaryTransparency::new(true, transparent),
        );
        assert_eq!(settings.transparent, transparent);
        assert!(!settings.blur);
    }
}
