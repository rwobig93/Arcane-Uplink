use super::super::features::FeatureId;
use super::super::routing::ROUTES;
use super::*;

mod dialog_layer;
mod no_window;
mod raise;

fn launch(ctx: AppCtx, session: Session) -> (App, Task<Message>) {
    let boot = Boot {
        ctx,
        themes: ThemeSource::detached(),
        host_events: HostBridge::new().slot,
    };
    App::new(boot, session)
}

/// A shell whose window can be hidden, as on Windows and X11.
fn app(runtime: &tokio::runtime::Runtime) -> App {
    let _guard = runtime.enter();
    let session = Session {
        hide: HideStrategy::SetHidden,
        create_tray: |ctx| ctx.startup.set_tray_created(true),
    };
    launch(AppCtx::detached(runtime.handle().clone()), session).0
}

#[test]
fn the_interface_scale_follows_the_screen_and_leaves_the_stored_geometry_alone() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    let _guard = runtime.enter();
    let saved = WindowGeometry {
        x: 120.0,
        y: 60.0,
        width: 1100.0,
        height: 700.0,
        scale: 1.25,
        maximized: false,
    };
    app.ctx
        .ui
        .set_ui_state_or(keys::MAIN_WINDOW, Some(saved), None);
    let main = app.main;
    let _ = app.update(Message::ScreenMeasured(Some(Size::new(1920.0, 1040.0))));

    app.ctx.ui.interface_scale = 150;
    let _ = app.update(Message::Guidance(false));
    assert_eq!(app.scale_factor(main), 1.5);
    assert_eq!(app.ctx.ui.main_window(), Some(saved));

    let _ = app.update(Message::ScreenMeasured(Some(Size::new(1366.0, 728.0))));
    assert_eq!(app.scale_factor(main), 1.1);
    assert_eq!(app.ctx.ui.interface_scale, 150, "the choice is kept");
    assert_eq!(app.ctx.ui.main_window(), Some(saved));

    let _ = app.update(Message::ScreenMeasured(Some(Size::new(1920.0, 1040.0))));
    assert_eq!(app.scale_factor(main), 1.5);
}

#[test]
fn one_frame_stream_serves_every_animating_source() {
    use crate::features::settings;
    use crate::kit::toast::ToastOptions;

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    let _guard = runtime.enter();
    let settled = app.ctx.clock.now() + Duration::from_secs(60);
    app.ctx.clock = crate::motion::MotionClock::new(settled, false);
    let frame_streams =
        |app: &App| crate::motion::frame_stream_count(app.subscription(), Message::Frame);
    assert!(!app.wants_frames(), "an idle app wants no frames");
    assert_eq!(frame_streams(&app), 0);

    app.navigate(Route::Settings);
    let _ = app.features.update(
        FeatureMessage::Settings(settings::Message::Tab(1)),
        &mut app.ctx,
    );
    app.ctx
        .toasts
        .push(ToastOptions::info("moving"), &app.ctx.clock);
    assert!(app.sidebar.is_animating(&app.ctx.clock));
    assert!(app.ctx.toasts.is_animating(&app.ctx.clock));
    assert!(app.features.wants_frames(&app.ctx));
    assert!(app.wants_frames());
    // The hidden-window gate is process-wide state other tests flip, so only a window that
    // showed throughout is held to exactly one stream.
    let shown_before = crate::motion::main_shown();
    let streams = frame_streams(&app);
    if shown_before && crate::motion::main_shown() {
        assert_eq!(streams, 1);
    } else {
        assert!(streams <= 1);
    }

    app.ctx
        .clock
        .tick(app.ctx.clock.now() + Duration::from_secs(60));
    assert!(!app.wants_frames(), "settled sources stop the stream");
    assert_eq!(frame_streams(&app), 0);
}

#[test]
fn only_animation_ticks_skip_the_tray_and_glass_sync() {
    assert!(is_animation_tick(&Message::Frame(Instant::now())));
    assert!(is_animation_tick(&Message::ToastTick(Instant::now())));
    assert!(!is_animation_tick(&Message::ShowMain));
}

#[test]
fn tab_moves_focus_forward_and_shift_tab_backward_unless_captured() {
    use keyboard::key::Named;
    use keyboard::{Key, Modifiers};
    let tab = Key::Named(Named::Tab);
    let ignored = event::Status::Ignored;
    assert!(matches!(
        focus_move(&tab, Modifiers::empty(), ignored),
        Some(Message::FocusMove(false))
    ));
    assert!(matches!(
        focus_move(&tab, Modifiers::SHIFT, ignored),
        Some(Message::FocusMove(true))
    ));
    assert!(focus_move(&tab, Modifiers::empty(), event::Status::Captured).is_none());
    assert!(focus_move(&Key::Named(Named::Enter), Modifiers::empty(), ignored).is_none());
}

#[test]
fn navigate_selects_the_matching_feature_for_every_route() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    let mut seen = Vec::new();
    for route in ROUTES {
        let _ = app.update(Message::Navigate(route));
        assert_eq!(app.ctx.route, route);
        let feature = FeatureId::for_route(app.ctx.route);
        assert!(!seen.contains(&feature), "{feature:?} owns two routes");
        seen.push(feature);
    }
    assert_eq!(seen.len(), ROUTES.len());
}

#[test]
fn fresh_navigation_resets_only_events_and_alerts() {
    assert!(matches!(
        primary_tab_message(Route::Events),
        Some(FeatureMessage::Events(
            crate::features::events::Message::ShowPrimary
        ))
    ));
    assert!(matches!(
        primary_tab_message(Route::Alerts),
        Some(FeatureMessage::Alerts(
            crate::features::alerts::Message::ShowPrimary
        ))
    ));
    for route in ROUTES {
        if !matches!(route, Route::Events | Route::Alerts) {
            assert!(primary_tab_message(route).is_none(), "{route:?}");
        }
    }
}

#[test]
fn navigate_fresh_selects_the_route_and_plain_navigate_asks_for_no_reset() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    let _ = app.update(Message::NavigateFresh(Route::Alerts));
    assert_eq!(app.ctx.route, Route::Alerts);
    let plain = app.update(Message::Navigate(Route::Events));
    assert_eq!(app.ctx.route, Route::Events);
    assert_eq!(plain.units(), 0);
}

#[test]
fn a_scoped_navigation_shows_the_route_and_sends_one_feature_message() {
    use super::super::scope::RouteScope;
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    app.ctx.navigate_scoped(
        Route::Installs,
        RouteScope::InstallsPackage {
            key: "pkg".into(),
            at_unix_ms: None,
        },
    );
    let task = app.update(Message::Guidance(false));
    assert_eq!(app.ctx.route, Route::Installs);
    assert_eq!(task.units(), 1);
    assert!(app.ctx.take_scope_request().is_none());

    app.ctx.navigate_scoped(
        Route::Installs,
        RouteScope::InstallsPackage {
            key: "pkg".into(),
            at_unix_ms: None,
        },
    );
    app.ctx.navigate(Route::About);
    let plain = app.update(Message::Guidance(false));
    assert_eq!(app.ctx.route, Route::About);
    assert_eq!(
        plain.units(),
        0,
        "a stale scope must not follow a plain navigation"
    );
}

#[test]
fn a_network_history_scope_shows_the_network_screen_and_sends_one_feature_message() {
    use super::super::scope::RouteScope;
    use crate::features::network::HistoryScope;
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    app.ctx.navigate_scoped(
        Route::Network,
        RouteScope::NetworkHistory(HistoryScope {
            app_identity_id: "app-1".into(),
            display_name: "Alpha".into(),
        }),
    );
    let task = app.update(Message::Guidance(false));
    assert_eq!(app.ctx.route, Route::Network);
    assert_eq!(task.units(), 1);
    assert!(app.ctx.take_scope_request().is_none());
}

#[test]
fn an_incident_scope_shows_reachability_and_sends_one_feature_message() {
    use super::super::scope::RouteScope;
    use crate::features::reachability::IncidentLink;
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    app.ctx.navigate_scoped(
        Route::Reachability,
        RouteScope::ReachabilityIncident(IncidentLink {
            kind: uplink_proto::reachability::ReachabilityEventKind::EndpointDown,
            target_id: "t".into(),
            ts_unix_ms: 7,
        }),
    );
    let task = app.update(Message::Guidance(false));
    assert_eq!(app.ctx.route, Route::Reachability);
    assert_eq!(task.units(), 1);
}

#[test]
fn a_destination_selects_its_tab_and_one_without_a_tab_resets_to_the_first() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    let task = app.update(Message::NavigateDestination(
        Destination::parse("settings/os").unwrap(),
    ));
    assert_eq!(app.ctx.route, Route::Settings);
    assert_eq!(task.units(), 1);

    app.ctx
        .navigate_destination(Destination::parse("events/types").unwrap());
    let task = app.update(Message::Guidance(false));
    assert_eq!(app.ctx.route, Route::Events);
    assert_eq!(task.units(), 1);

    let plain = app.update(Message::NavigateDestination(Route::Network.into()));
    assert_eq!(app.ctx.route, Route::Network);
    assert_eq!(plain.units(), 0);
}

#[test]
fn a_selection_waits_until_the_tab_is_shown_and_ends_once_its_screen_applied_it() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    let _ = app.update(Message::NavigateDestination(
        Destination::parse("overview?fix=open").unwrap(),
    ));
    assert!(app.pending_selection.is_some());
    assert!(
        !app.guidance_open,
        "nothing applies before the route is armed"
    );

    let _ = app.update(Message::SelectionArmed);
    assert!(
        app.guidance_open,
        "the detached context has no agent, so the banner is up"
    );
    assert!(app.pending_selection.is_none());
}

#[test]
fn a_selection_whose_data_never_arrives_stays_pending_until_the_user_leaves_the_route() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    let _ = app.update(Message::NavigateDestination(
        Destination::parse("alerts/rules?edit=CPU stays high").unwrap(),
    ));
    let _ = app.update(Message::SelectionArmed);
    assert_eq!(app.ctx.route, Route::Alerts);
    assert!(app.pending_selection.is_some(), "no rules have loaded");

    let _ = app.update(Message::Navigate(Route::Alerts));
    assert!(
        app.pending_selection.is_some(),
        "staying on the route keeps it"
    );
    let _ = app.update(Message::Navigate(Route::About));
    assert!(app.pending_selection.is_none());
}

#[test]
fn a_destination_without_a_selection_drops_one_still_pending() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    let _ = app.update(Message::NavigateDestination(
        Destination::parse("alerts/rules?edit=x").unwrap(),
    ));
    assert!(app.pending_selection.is_some());
    let _ = app.update(Message::NavigateDestination(
        Destination::parse("alerts/rules").unwrap(),
    ));
    assert!(app.pending_selection.is_none());
}

#[test]
fn the_main_window_is_registered_and_hidden_state_starts_false() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let app = app(&runtime);
    assert_eq!(app.windows.get(&app.main), Some(&WindowKind::Main));
    assert!(!app.ctx.main_visible);
}

#[test]
fn hiding_by_closing_the_window_keeps_the_app_alive_and_showing_opens_a_new_main() {
    use super::super::startup::HideStrategy;
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    let first = app.main;
    app.ctx.main_visible = true;

    let _ = app.hide_main_with(HideStrategy::CloseWindow);
    assert!(!app.ctx.main_visible);
    assert!(
        !app.windows.contains_key(&first),
        "the closed window is forgotten"
    );
    // Its close event must not read as the user closing the app: no main is registered,
    // so the handler finds nothing to shut down.
    let _ = app.update(Message::WindowClosed(first));
    assert!(!app.windows.values().any(|kind| *kind == WindowKind::Main));

    let _ = app.update(Message::ShowMain);
    assert_ne!(app.main, first, "a replacement window is opened");
    assert_eq!(app.windows.get(&app.main), Some(&WindowKind::Main));
    assert!(app.main_reopening);
    assert!(
        !app.ctx.main_visible,
        "revealed only once the window reports open"
    );

    let _ = app.update(Message::WindowOpened(app.main));
    assert!(!app.main_reopening);
    assert!(app.ctx.main_visible);
}

#[test]
fn hiding_with_the_hidden_mode_keeps_the_same_window() {
    use super::super::startup::HideStrategy;
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    let main = app.main;
    app.ctx.main_visible = true;
    let _ = app.hide_main_with(HideStrategy::SetHidden);
    assert!(!app.ctx.main_visible);
    assert_eq!(app.windows.get(&main), Some(&WindowKind::Main));
    let _ = app.update(Message::ShowMain);
    assert_eq!(app.main, main);
    assert!(!app.main_reopening);
    assert!(app.ctx.main_visible);
}

#[test]
fn a_popup_registers_its_window_and_forgets_it_once_closed() {
    use super::super::popup::{Anchor, PopupKind, PopupRequest};
    use crate::kit::context_menu::{ContextMenu, MenuItem};
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    let menu = ContextMenu::new().item(MenuItem::new("Show", Message::ShowMain));
    let request = PopupRequest::new(
        PopupKind::Tray,
        menu,
        Anchor::Pointer {
            local: iced::Point::ORIGIN,
        },
    );
    let _ = app.update(request.into_message());
    assert!(app.popup.is_open());
    let popups: Vec<window::Id> = app
        .windows
        .iter()
        .filter(|(_, kind)| **kind == WindowKind::Popup)
        .map(|(id, _)| *id)
        .collect();
    if let Some(window) = app.popup.window() {
        assert_eq!(popups, vec![window]);
        let _ = app.update(Message::WindowClosed(window));
        assert!(!app.popup.is_open());
        assert!(!app.windows.contains_key(&window));
    }
}

#[test]
fn secondary_windows_are_transparent_only_on_x11_under_a_transparent_main_window() {
    for (x11, main, expected) in [
        (true, true, true),
        (true, false, false),
        (false, true, false),
        (false, false, false),
    ] {
        let mut settings = window::Settings {
            transparent: !expected,
            ..window::Settings::default()
        };
        SecondaryTransparency::new(x11, main).apply(&mut settings);
        assert_eq!(settings.transparent, expected, "x11={x11} main={main}");
    }
}

#[test]
fn widget_and_popup_windows_paint_opaque_in_every_builtin_theme() {
    use crate::theme::{ThemeRegistry, ThemeRuntime};
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    let widget = window::Id::unique();
    let popup = window::Id::unique();
    app.windows
        .insert(widget, WindowKind::Widget("strip".into()));
    app.windows.insert(popup, WindowKind::Popup);
    let registry = ThemeRegistry::builtin();
    for spec in registry.all() {
        app.ctx.theme = ThemeRuntime::new(registry.clone(), &spec.id, app.ctx.clock.now());
        for id in [widget, popup] {
            let background = app.theme(id).palette().background;
            assert_eq!(background.a, 1.0, "{}", spec.id);
        }
    }
}

#[test]
fn a_translucent_custom_base_colour_stays_opaque_in_transparent_widget_and_popup_windows() {
    use crate::theme::{ThemeLoader, ThemeRegistry, ThemeRuntime};
    let dir = std::env::temp_dir().join(format!("uplink-app-translucent-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("t.json"),
        r##"{"id":"t","extends":"glass","palette":{"base":"#10203080"}}"##,
    )
    .unwrap();
    let mut registry = ThemeRegistry::builtin();
    let report = ThemeLoader::new(&dir).load(&registry);
    registry.set_custom(report);
    let _ = std::fs::remove_dir_all(&dir);

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    app.ctx.theme = ThemeRuntime::new(registry, "t", app.ctx.clock.now());
    let (widget, popup) = (window::Id::unique(), window::Id::unique());
    app.windows
        .insert(widget, WindowKind::Widget("strip".into()));
    app.windows.insert(popup, WindowKind::Popup);
    let base = app.ctx.palette().base;
    assert!(base.a < 1.0);
    for id in [widget, popup] {
        app.ctx.secondary_transparency = SecondaryTransparency::new(true, true);
        assert_eq!(
            app.theme(id).palette().background,
            iced::Color { a: 1.0, ..base }
        );
        app.ctx.secondary_transparency = SecondaryTransparency::default();
        assert_eq!(app.theme(id).palette().background, base);
    }
}

#[test]
fn connection_events_drive_degraded_mode() {
    use uplink_proto::client::ConnectionStatus;
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    let _ = app.update(Message::Host(vec![HostEvent::Connection(
        ConnectionStatus::Connected {
            protocol_version: 1,
            agent_version: "x".into(),
        },
    )]));
    assert!(!app.ctx.degraded().degraded);
    let _ = app.update(Message::Host(vec![HostEvent::Connection(
        ConnectionStatus::Disconnected {
            last_error: None,
            access_denied: false,
            retry_in_ms: 10,
        },
    )]));
    assert!(app.ctx.degraded().degraded);
}

/// The identities of the subscriptions that `subscription` runs.
fn identities<M>(subscription: iced::Subscription<M>) -> Vec<u64> {
    use iced::advanced::subscription::{into_recipes, Hasher};
    use std::hash::Hasher as _;
    into_recipes(subscription)
        .iter()
        .map(|recipe| {
            let mut hasher = Hasher::default();
            recipe.hash(&mut hasher);
            hasher.finish()
        })
        .collect()
}

/// A change without an answer may have been made, so every screen that sends
/// changes starts its reload again.
#[test]
fn an_unconfirmed_change_makes_the_screens_read_their_state_again() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    let before = identities(app.features.subscription(&app.ctx));
    assert_eq!(before, identities(app.features.subscription(&app.ctx)));
    let _ = app.update(Message::Host(vec![HostEvent::ChangeUnconfirmed]));
    let after = identities(app.features.subscription(&app.ctx));
    let restarted = after.iter().filter(|id| !before.contains(id)).count();
    // Alerts, Events, Reachability, Settings and Updates.
    assert_eq!(restarted, 5);
}

#[test]
fn a_batch_applies_every_event_in_order() {
    use uplink_proto::client::ConnectionStatus;
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    let connected = HostEvent::Connection(ConnectionStatus::Connected {
        protocol_version: 1,
        agent_version: "x".into(),
    });
    let disconnected = HostEvent::Connection(ConnectionStatus::Disconnected {
        last_error: None,
        access_denied: false,
        retry_in_ms: 10,
    });
    let _ = app.update(Message::Host(vec![
        disconnected.clone(),
        connected.clone(),
        HostEvent::PillarMode { agent: true },
    ]));
    assert!(!app.ctx.degraded().degraded);
    assert!(app.ctx.pillars_via_agent);
    let _ = app.update(Message::Host(vec![connected, disconnected]));
    assert!(app.ctx.degraded().degraded);
}

fn unread_event(subscription: u64, count: u32) -> HostEvent {
    use uplink_host::ipc::{PillarMessage, RouteMode};
    use uplink_proto::events::Event;
    let message = PillarMessage::Event {
        source: RouteMode::Agent,
        data: serde_json::to_value(Event::UnreadCount(count)).unwrap(),
    };
    HostEvent::Pillar {
        subscription,
        data: serde_json::to_value(message).unwrap(),
    }
}

#[test]
fn a_pillar_batch_reaches_each_owner_in_order_within_one_update() {
    use uplink_proto::client::ConnectionStatus;
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    let unread = app
        .ctx
        .events_feed
        .unread_subscription()
        .expect("the unread subscription opens detached");
    let _ = app.update(Message::Host(vec![
        HostEvent::Connection(ConnectionStatus::Connected {
            protocol_version: 1,
            agent_version: "x".into(),
        }),
        unread_event(unread, 3),
        unread_event(unread, 7),
    ]));
    assert_eq!(app.ctx.sidebar.events_unread, 7);
    let _ = app.update(Message::Host(vec![
        unread_event(unread, 9),
        HostEvent::PillarLagged {
            subscription: unread,
        },
    ]));
    assert_eq!(app.ctx.sidebar.events_unread, 9);
}

#[test]
fn pillar_events_route_to_the_owner_that_opened_the_subscription() {
    let event = || PillarEvent::resync();
    for owner in [
        "alerts",
        "installs",
        "network",
        "overview",
        "reachability",
        "resources",
        "updates",
    ] {
        assert!(
            matches!(pillar_message(owner, event()), Some(Message::Feature(_))),
            "{owner}"
        );
    }
    assert!(matches!(
        pillar_message("notifications", event()),
        Some(Message::Notifications(_))
    ));
    assert!(matches!(
        pillar_message("events-feed", event()),
        Some(Message::EventsFeed(_))
    ));
    assert!(pillar_message("nobody", event()).is_none());
}

mod elevation {
    use super::*;
    use crate::client::Failure;
    use crate::kit::toast::{ToastKind, ERROR_DURATION};

    fn relaunch_ok(_: &[String]) -> Result<ElevatedChild, ElevationError> {
        Ok(ElevatedChild::untracked(Some(4242)))
    }

    fn relaunch_cancelled(_: &[String]) -> Result<ElevatedChild, ElevationError> {
        Err(ElevationError::Cancelled)
    }

    fn relaunch_failed(_: &[String]) -> Result<ElevatedChild, ElevationError> {
        Err(ElevationError::Failed("no shell".into()))
    }

    fn relaunch_forbidden(_: &[String]) -> Result<ElevatedChild, ElevationError> {
        panic!("must not relaunch");
    }

    fn elevatable(runtime: &tokio::runtime::Runtime, relaunch: Relaunch) -> App {
        let mut app = app(runtime);
        app.ctx.can_request_elevation = true;
        app.relaunch = relaunch;
        app
    }

    /// Delivers the answer the app's relaunch function gives, as the worker thread would.
    fn answer_prompt(app: &mut App) {
        let answer = (app.relaunch)(&[]);
        let _ = app.update(Message::Relaunched(Arc::new(Mutex::new(Some(answer)))));
    }

    fn toasts_of(app: &App, kind: ToastKind) -> Vec<ToastOptions> {
        app.ctx
            .toasts
            .options()
            .filter(|o| o.kind == kind)
            .cloned()
            .collect()
    }

    #[test]
    fn the_run_as_administrator_action_maps_to_elevate() {
        assert!(matches!(
            toast_action_message(ToastActionKind::RunAsAdministrator),
            Message::Elevate
        ));
    }

    #[test]
    fn an_action_on_a_live_elevation_toast_yields_elevate() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = elevatable(&runtime, relaunch_forbidden);
        let t0 = app.ctx.clock.now();
        let id = app.ctx.toast_failure("Could not save", &Failure::Denied);
        app.ctx.clock.tick(t0 + Duration::from_secs(9));
        assert!(matches!(
            app.toast_action(ToastMessage::Action(id)),
            Some(Message::Elevate)
        ));
        assert!(app.toast_action(ToastMessage::Action(id)).is_none());
    }

    #[test]
    fn an_expired_elevation_toast_yields_nothing() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = elevatable(&runtime, relaunch_forbidden);
        let t0 = app.ctx.clock.now();
        let id = app.ctx.toast_failure("Could not save", &Failure::Denied);
        app.ctx
            .clock
            .tick(t0 + ERROR_DURATION + Duration::from_millis(1));
        assert!(app.toast_action(ToastMessage::Action(id)).is_none());
    }

    #[test]
    fn closing_an_elevation_toast_yields_nothing() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = elevatable(&runtime, relaunch_forbidden);
        let id = app.ctx.toast_failure("Could not save", &Failure::Denied);
        assert!(app.toast_action(ToastMessage::Dismiss(id)).is_none());
        assert!(app.toast_action(ToastMessage::Action(id)).is_none());
    }

    #[test]
    fn a_successful_relaunch_hands_over_on_the_current_route_and_exits() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = elevatable(&runtime, relaunch_ok);
        let _ = app.update(Message::Navigate(Route::Settings));
        let _ = app.update(Message::Elevate);
        assert_eq!(app.relaunching, Relaunching::Prompting);

        answer_prompt(&mut app);
        assert_eq!(
            app.relaunching,
            Relaunching::HandingOver(RelaunchKind::Elevate)
        );

        let _ = app.update(Message::Handover(single_instance::Handover::Done));
        assert_eq!(app.relaunching, Relaunching::Exiting);
    }

    #[test]
    fn a_second_elevate_while_prompting_is_ignored() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = elevatable(&runtime, relaunch_forbidden);
        let _ = app.update(Message::Elevate);
        assert_eq!(app.relaunching, Relaunching::Prompting);
        let _ = app.update(Message::Elevate);
        assert_eq!(app.relaunching, Relaunching::Prompting);
    }

    #[test]
    fn an_answer_without_a_prompt_is_ignored() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = elevatable(&runtime, relaunch_ok);
        answer_prompt(&mut app);
        assert_eq!(app.relaunching, Relaunching::Idle);
    }

    #[test]
    fn an_abandoned_handover_keeps_running_and_reports_it() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = elevatable(&runtime, relaunch_ok);
        let _ = app.update(Message::Elevate);
        answer_prompt(&mut app);
        let _ = app.update(Message::Handover(single_instance::Handover::Abandoned));
        assert_eq!(app.relaunching, Relaunching::Idle);
        assert_eq!(toasts_of(&app, ToastKind::Error).len(), 1);
    }

    #[test]
    fn a_cancelled_relaunch_keeps_running_with_an_info_toast() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = elevatable(&runtime, relaunch_cancelled);
        let _ = app.update(Message::Elevate);
        answer_prompt(&mut app);
        assert_eq!(app.relaunching, Relaunching::Idle);
        let infos = toasts_of(&app, ToastKind::Info);
        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0].message, "Administrator request was cancelled");
        assert!(toasts_of(&app, ToastKind::Error).is_empty());
    }

    #[test]
    fn a_failed_relaunch_keeps_running_with_an_error_toast() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = elevatable(&runtime, relaunch_failed);
        let _ = app.update(Message::Elevate);
        answer_prompt(&mut app);
        assert_eq!(app.relaunching, Relaunching::Idle);
        let errors = toasts_of(&app, ToastKind::Error);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].message, ELEVATION_FAILED);
    }

    #[test]
    fn elevate_does_nothing_when_elevation_cannot_be_requested() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = elevatable(&runtime, relaunch_forbidden);
        app.ctx.can_request_elevation = false;
        let _ = app.update(Message::Elevate);
        assert_eq!(app.relaunching, Relaunching::Idle);
    }

    fn running_elevated(runtime: &tokio::runtime::Runtime, relaunch: Relaunch) -> App {
        let mut app = elevatable(runtime, relaunch);
        app.ctx.ui.run_elevated = true;
        app
    }

    #[test]
    fn the_setting_relaunches_at_start_with_the_launch_args_and_holds_the_window() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = running_elevated(&runtime, relaunch_ok);
        let _ = app.elevate_at_start(AdminAccess::Administrator);
        assert_eq!(app.relaunching, Relaunching::Prompting);

        let _ = app.update(Message::WindowOpened(app.main));
        assert!(app.held_start.main_opened);
        assert!(!app.ctx.main_visible);

        answer_prompt(&mut app);
        assert_eq!(
            app.relaunching,
            Relaunching::HandingOver(RelaunchKind::Elevate)
        );

        let _ = app.update(Message::Handover(single_instance::Handover::Done));
        assert_eq!(app.relaunching, Relaunching::Exiting);
    }

    #[test]
    fn an_abandoned_start_up_handover_releases_what_it_held() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = running_elevated(&runtime, relaunch_ok);
        let _ = app.elevate_at_start(AdminAccess::Administrator);
        answer_prompt(&mut app);
        app.held_start.widgets = Some(Task::none());
        let _ = app.update(Message::Handover(single_instance::Handover::Abandoned));
        assert_eq!(app.relaunching, Relaunching::Idle);
        assert!(app.held_start.widgets.is_none());
        assert!(!app.held_start.main_opened);
        assert_eq!(toasts_of(&app, ToastKind::Error).len(), 1);
    }

    #[test]
    fn a_cancelled_start_up_prompt_continues_unelevated_with_an_info_toast() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = running_elevated(&runtime, relaunch_cancelled);
        let _ = app.elevate_at_start(AdminAccess::Administrator);
        answer_prompt(&mut app);
        assert_eq!(app.relaunching, Relaunching::Idle);
        assert!(!app.held_start.main_opened);
        assert_eq!(toasts_of(&app, ToastKind::Info).len(), 1);
        assert!(toasts_of(&app, ToastKind::Error).is_empty());
    }

    #[test]
    fn cancel_releases_the_held_start() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = running_elevated(&runtime, relaunch_cancelled);
        let _ = app.elevate_at_start(AdminAccess::Administrator);
        let _ = app.update(Message::WindowOpened(app.main));
        app.held_start.widgets = Some(Task::none());
        assert!(app.held_start.main_opened);
        answer_prompt(&mut app);
        assert_eq!(app.relaunching, Relaunching::Idle);
        assert!(!app.held_start.main_opened);
        assert!(app.held_start.widgets.is_none());
    }

    #[test]
    fn nothing_relaunches_at_start_when_the_setting_is_off_or_elevation_is_unavailable() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut off = elevatable(&runtime, relaunch_forbidden);
        off.ctx.ui.run_elevated = false;
        let _ = off.elevate_at_start(AdminAccess::Administrator);
        assert_eq!(off.relaunching, Relaunching::Idle);

        let mut unavailable = running_elevated(&runtime, relaunch_forbidden);
        unavailable.ctx.can_request_elevation = false;
        let _ = unavailable.elevate_at_start(AdminAccess::Administrator);
        assert_eq!(unavailable.relaunching, Relaunching::Idle);
    }
}

mod restart {
    use std::cell::RefCell;

    use super::*;
    use crate::config::{TitleBar, UiConfig};
    use crate::kit::toast::ToastKind;

    thread_local! {
        static SPAWNED: RefCell<Vec<Vec<String>>> = const { RefCell::new(Vec::new()) };
    }

    fn spawned() -> Vec<Vec<String>> {
        SPAWNED.with(|calls| calls.borrow().clone())
    }

    fn spawn_ok(args: &[String]) -> std::io::Result<RelaunchedChild> {
        SPAWNED.with(|calls| calls.borrow_mut().push(args.to_vec()));
        Ok(RelaunchedChild::untracked())
    }

    fn spawn_failed(_: &[String]) -> std::io::Result<RelaunchedChild> {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "executable missing",
        ))
    }

    fn restartable(runtime: &tokio::runtime::Runtime, restart: Restart) -> App {
        let mut app = app(runtime);
        app.restart = restart;
        app
    }

    fn errors(app: &App) -> Vec<ToastOptions> {
        app.ctx
            .toasts
            .options()
            .filter(|o| o.kind == ToastKind::Error)
            .cloned()
            .collect()
    }

    fn tick(app: &mut App) {
        let _ = app.update(Message::ToastTick(Instant::now()));
    }

    #[test]
    fn a_restart_request_opens_the_prompt_and_later_closes_it() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = restartable(&runtime, spawn_ok);
        app.ctx.chrome.request_restart("Graphics mode");
        tick(&mut app);
        assert_eq!(
            app.restart_prompt,
            Some(RestartPrompt::new("Graphics mode"))
        );
        let _ = app.update(Message::RestartLater);
        assert_eq!(app.restart_prompt, None);
        assert!(spawned().is_empty());
    }

    #[test]
    fn restart_now_spawns_once_on_the_current_route_and_exits_after_the_handover() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = restartable(&runtime, spawn_ok);
        let _ = app.update(Message::Navigate(Route::Settings));
        app.ctx.chrome.request_restart("Rounded window corners");
        tick(&mut app);
        let _ = app.update(Message::RestartNow);
        assert_eq!(app.restart_prompt, None);
        assert_eq!(
            app.relaunching,
            Relaunching::HandingOver(RelaunchKind::Restart)
        );
        let pid = std::process::id().to_string();
        assert_eq!(
            spawned(),
            vec![vec![
                "--route".to_owned(),
                "settings".to_owned(),
                "--replace-pid".to_owned(),
                pid,
                "--no-elevate".to_owned(),
            ]]
        );

        let _ = app.update(Message::RestartNow);
        let _ = app.update(Message::Elevate);
        assert_eq!(spawned().len(), 1, "one relaunch per handover");

        let _ = app.update(Message::Handover(single_instance::Handover::Done));
        assert_eq!(app.relaunching, Relaunching::Exiting);
    }

    #[test]
    fn an_abandoned_restart_keeps_running_with_its_own_toast() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = restartable(&runtime, spawn_ok);
        let _ = app.update(Message::RestartNow);
        let _ = app.update(Message::Handover(single_instance::Handover::Abandoned));
        assert_eq!(app.relaunching, Relaunching::Idle);
        let errors = errors(&app);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].message, "The restarted app did not take over");
        assert_eq!(errors[0].title.as_deref(), Some("Could not restart"));
    }

    #[test]
    fn a_failed_spawn_keeps_running_with_the_reason() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = restartable(&runtime, spawn_failed);
        let _ = app.update(Message::RestartNow);
        assert_eq!(app.relaunching, Relaunching::Idle);
        let errors = errors(&app);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].message, RESTART_FAILED);
        assert_eq!(errors[0].title.as_deref(), Some("Could not restart"));
    }

    fn linux_surface(rounded: bool, compositing: Compositing) -> RoundedSurface {
        let config = UiConfig {
            rounded_corners: rounded,
            title_bar: TitleBar::Themed,
            ..UiConfig::default()
        };
        RoundedSurface::decide(
            rounded_surface::Os::Linux,
            &config,
            true,
            compositing,
            true,
            false,
        )
    }

    #[test]
    fn turning_rounded_corners_on_after_an_opaque_launch_asks_to_restart() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = restartable(&runtime, spawn_ok);
        app.ctx.update_config(|c| {
            c.rounded_corners = false;
            c.title_bar = TitleBar::Themed;
        });
        tick(&mut app);
        app.rounded = linux_surface(false, Compositing::Composited);
        app.ctx.update_config(|c| c.rounded_corners = true);
        tick(&mut app);
        assert_eq!(
            app.restart_prompt,
            Some(RestartPrompt::new(rounded_surface::RESTART_REASON))
        );
        let _ = app.update(Message::RestartLater);
        app.ctx.update_config(|c| c.rounded_corners = false);
        tick(&mut app);
        assert_eq!(app.restart_prompt, None, "turning off never asks");
    }

    #[test]
    fn a_compositor_appearing_after_an_opaque_launch_asks_to_restart() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = restartable(&runtime, spawn_ok);
        app.ctx.update_config(|c| {
            c.rounded_corners = true;
            c.title_bar = TitleBar::Themed;
        });
        tick(&mut app);
        app.rounded = linux_surface(true, Compositing::NotComposited);
        let _ = app.update(Message::CompositingChanged(Compositing::Composited));
        assert_eq!(
            app.restart_prompt,
            Some(RestartPrompt::new(rounded_surface::RESTART_REASON))
        );
    }

    #[test]
    fn a_transparent_window_paints_square_and_opaque_while_the_compositor_is_off() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = restartable(&runtime, spawn_ok);
        app.ctx.update_config(|c| {
            c.rounded_corners = true;
            c.title_bar = TitleBar::Themed;
            c.corner_radius = 12;
        });
        tick(&mut app);
        app.rounded = linux_surface(true, Compositing::Composited);
        app.rounded
            .on_main_opened(crate::theme::glass::SurfaceAlpha::Composited);
        assert_eq!(app.main_radius(), 12.0);
        assert_eq!(app.theme(app.main).palette().background.a, 0.0);

        let _ = app.update(Message::CompositingChanged(Compositing::NotComposited));
        assert_eq!(app.main_radius(), 0.0);
        assert_eq!(app.theme(app.main).palette().background.a, 1.0);
        assert_eq!(app.restart_prompt, None);

        let _ = app.update(Message::CompositingChanged(Compositing::Composited));
        assert_eq!(app.main_radius(), 12.0);
    }
}

#[test]
fn a_hidden_main_window_does_not_build_its_page() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    let main = app.main;
    assert!(!app.ctx.main_visible);

    drop(app.view(main));
    let _ = app.update(Message::Frame(Instant::now()));
    let _ = app.update(Message::Navigate(Route::Settings));
    drop(app.view(main));
    assert_eq!(app.main_page_builds.get(), 0);

    app.ctx.main_visible = true;
    drop(app.view(main));
    assert_eq!(
        app.main_page_builds.get(),
        1,
        "showing builds the page once"
    );
    drop(app.view(main));
    assert_eq!(
        app.main_page_builds.get(),
        2,
        "a visible window builds per frame"
    );

    app.ctx.main_visible = false;
    drop(app.view(main));
    assert_eq!(app.main_page_builds.get(), 2);
}

mod update_restart {
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    use uplink_host::tray_settings::TraySettingsStore;
    use uplink_proto::client::ConnectionStatus;
    use uplink_proto::updates::UpdateSettings;

    use super::super::update_restart::UpdateRestart;
    use super::*;
    use crate::entity::job::tests::delete_target;
    use crate::entity::{EntityVerb, FlowMessage};
    use crate::features::{events, reachability, updates};
    use crate::format::ExportFormat;
    use crate::kit::export::ExportOutcome;

    thread_local! {
        static SPAWNED: RefCell<Vec<Vec<String>>> = const { RefCell::new(Vec::new()) };
    }

    fn spawned() -> usize {
        SPAWNED.with(|calls| calls.borrow().len())
    }

    fn spawn_ok(args: &[String]) -> std::io::Result<RelaunchedChild> {
        SPAWNED.with(|calls| calls.borrow_mut().push(args.to_vec()));
        Ok(RelaunchedChild::untracked())
    }

    fn spawn_failed(args: &[String]) -> std::io::Result<RelaunchedChild> {
        SPAWNED.with(|calls| calls.borrow_mut().push(args.to_vec()));
        Err(std::io::ErrorKind::NotFound.into())
    }

    fn scratch() -> PathBuf {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "uplink-app-update-restart-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        // An earlier run can have had the same process id.
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// A shell whose file was replaced, with its own tray settings.
    fn replaced(runtime: &tokio::runtime::Runtime) -> (App, PathBuf) {
        let mut app = app(runtime);
        let dir = scratch();
        app.ctx.tray_settings = Some(Arc::new(TraySettingsStore::in_dir(&dir)));
        app.ctx.main_visible = true;
        app.restart = spawn_ok;
        app.update_restart = UpdateRestart {
            replaced: || true,
            exit_ends_copy: || false,
            development: false,
            ..UpdateRestart::new()
        };
        (app, dir)
    }

    fn upgrade(app: &mut App) {
        let status = ConnectionStatus::Connected {
            protocol_version: 2,
            agent_version: "999.0.0".into(),
        };
        let _ = app.update(Message::Host(vec![HostEvent::Connection(status)]));
    }

    fn feature(app: &mut App, message: FeatureMessage) {
        let _ = app.update(Message::Feature(Box::new(message)));
    }

    /// Reads the saved flag without consuming it.
    fn hidden_flag(dir: &std::path::Path) -> bool {
        std::fs::read_to_string(dir.join("tray.json")).is_ok_and(|json| {
            json.replace(' ', "")
                .contains("\"hiddenAtUpdateExit\":true")
        })
    }

    fn banner_shown(app: &App) -> bool {
        app.update_restart
            .banner(app.relaunching, app.ctx.palette())
            .is_some()
    }

    #[test]
    fn an_update_restarts_once_on_the_current_page() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut app, dir) = replaced(&runtime);
        let _ = app.update(Message::Navigate(Route::Settings));
        upgrade(&mut app);
        upgrade(&mut app);
        assert_eq!(spawned(), 1);
        SPAWNED.with(|calls| assert_eq!(calls.borrow()[0][..2], ["--route", "settings"]));
        assert_eq!(
            app.relaunching,
            Relaunching::HandingOver(RelaunchKind::Restart)
        );
        assert!(!hidden_flag(&dir));
    }

    #[test]
    fn a_hidden_window_stays_hidden_and_an_abandoned_handover_is_not_retried() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut app, dir) = replaced(&runtime);
        app.ctx.main_visible = false;
        upgrade(&mut app);
        assert!(hidden_flag(&dir));
        let _ = app.update(Message::Handover(single_instance::Handover::Abandoned));
        upgrade(&mut app);
        assert_eq!(spawned(), 1, "one automatic attempt");
        assert!(!hidden_flag(&dir), "the flag is cleared");
        assert!(banner_shown(&app));
    }

    #[test]
    fn a_failed_start_clears_the_flag_and_leaves_the_banner() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut app, dir) = replaced(&runtime);
        app.restart = spawn_failed;
        app.ctx.main_visible = false;
        upgrade(&mut app);
        upgrade(&mut app);
        assert_eq!(spawned(), 1);
        assert_eq!(app.relaunching, Relaunching::Idle);
        assert!(!hidden_flag(&dir));
        assert!(banner_shown(&app));
    }

    #[test]
    fn the_setting_off_shows_the_banner_only() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut app, _) = replaced(&runtime);
        app.ctx.update_config(|c| c.restart_after_update = false);
        upgrade(&mut app);
        assert_eq!(spawned(), 0);
        assert!(banner_shown(&app));
        let _ = app.update(Message::RestartNow);
        assert_eq!(spawned(), 1);
    }

    #[test]
    fn nothing_restarts_where_the_copy_would_be_ended_with_this_process() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut app, _) = replaced(&runtime);
        app.update_restart.exit_ends_copy = || true;
        upgrade(&mut app);
        assert_eq!(spawned(), 0);
        assert!(banner_shown(&app));
    }

    #[test]
    fn a_restart_waits_for_a_dialog_to_close() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut app, _) = replaced(&runtime);
        feature(
            &mut app,
            FeatureMessage::Reachability(reachability::Message::AddTarget),
        );
        upgrade(&mut app);
        assert_eq!(spawned(), 0);
        assert!(banner_shown(&app));
        feature(
            &mut app,
            FeatureMessage::Reachability(reachability::Message::CloseEditor),
        );
        assert_eq!(spawned(), 1);
    }

    #[test]
    fn a_restart_waits_for_an_export_to_end() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut app, _) = replaced(&runtime);
        feature(
            &mut app,
            FeatureMessage::Events(events::Message::Export(ExportFormat::Csv)),
        );
        upgrade(&mut app);
        assert_eq!(spawned(), 0);
        feature(
            &mut app,
            FeatureMessage::Events(events::Message::Exported(ExportOutcome::Cancelled)),
        );
        assert_eq!(spawned(), 1);
    }

    #[test]
    fn a_restart_waits_for_a_delete_to_end() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut app, _) = replaced(&runtime);
        let opened =
            app.entity_flow
                .open(&mut app.ctx, delete_target(), EntityVerb::DeletePermanently);
        assert!(opened.is_ok());
        upgrade(&mut app);
        assert_eq!(spawned(), 0);
        let _ = app.update(Message::EntityFlow(FlowMessage::Cancel));
        assert_eq!(spawned(), 1);
    }

    #[test]
    fn a_restart_waits_for_an_unsaved_change() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut app, _) = replaced(&runtime);
        feature(
            &mut app,
            FeatureMessage::Updates(updates::Message::IntervalEdited("24".into())),
        );
        upgrade(&mut app);
        assert_eq!(spawned(), 0);
        feature(
            &mut app,
            FeatureMessage::Updates(updates::Message::Saved(Ok(UpdateSettings::default()))),
        );
        assert_eq!(spawned(), 1);
    }
}
