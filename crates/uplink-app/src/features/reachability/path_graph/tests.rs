use std::net::{IpAddr, Ipv4Addr};

use uplink_proto::reachability::{HopRef, HopStat};

use super::*;
use crate::features::reachability::model::path_layout::compute_path_layout;

#[test]
fn nodes_outside_the_view_are_culled() {
    let view = Rectangle::with_size(Size::new(400.0, 300.0));
    assert!(node_intersects(Point::new(200.0, 150.0), 1.0, view));
    assert!(node_intersects(Point::new(-60.0, 150.0), 1.0, view));
    assert!(!node_intersects(Point::new(-200.0, 150.0), 1.0, view));
    assert!(!node_intersects(Point::new(200.0, 500.0), 1.0, view));
    assert!(!node_intersects(Point::new(700.0, 150.0), 1.0, view));
}

#[test]
fn tooltip_stays_inside_the_view_at_every_edge() {
    let area = Rectangle::with_size(Size::new(400.0, 300.0));
    let size = Size::new(120.0, 80.0);
    for cursor in [
        Point::new(2.0, 2.0),
        Point::new(398.0, 2.0),
        Point::new(2.0, 298.0),
        Point::new(398.0, 298.0),
    ] {
        let o = tooltip_origin(cursor, size, area);
        assert!(o.x >= 0.0 && o.y >= 0.0);
        assert!(o.x + size.width <= 400.0 && o.y + size.height <= 300.0);
    }
}

fn hop(ttl: u8, loss_pct: f64) -> HopStat {
    HopStat {
        ttl,
        address: Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, ttl))),
        sent: 10,
        received: 10,
        loss_pct,
        rtt_min_ms: Some(1.0),
        rtt_avg_ms: Some(2.0),
        rtt_max_ms: Some(3.0),
        jitter_ms: Some(0.5),
        last_rtt_ms: Some(2.0),
        enrichment: None,
    }
}

#[test]
fn the_first_layout_snaps_and_a_changed_severity_eases() {
    let t0 = Instant::now();
    let clock = MotionClock::new(t0, false);
    let mut graph = PathGraph::new();
    graph.set_layout(compute_path_layout(&[hop(1, 0.0)], None, None), &clock);
    assert!(!graph.is_animating(&clock), "first layout appears at rest");

    graph.set_layout(compute_path_layout(&[hop(1, 80.0)], None, None), &clock);
    assert!(graph.is_animating(&clock));
    assert!(graph.has_danger_edges());

    let later = MotionClock::new(t0 + Duration::from_secs(2), false);
    assert!(!graph.is_animating(&later));
}

const OPEN: ScrollGate = ScrollGate {
    main_shown: true,
    focused: true,
    effects_off: false,
    smooth_scroll: true,
};

fn silent(graph: &PathGraph, clock: MotionClock) -> GraphProgram<'_, ()> {
    GraphProgram {
        graph,
        palette: Palette::default(),
        clock,
        selected: None,
        open: Box::new(|_, _| ()),
        context: Box::new(|_, _, _| ()),
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Sent {
    Open(u8),
    Context(u8, Point),
}

fn recording(graph: &PathGraph, clock: MotionClock) -> GraphProgram<'_, Sent> {
    GraphProgram {
        graph,
        palette: Palette::default(),
        clock,
        selected: None,
        open: Box::new(|ttl, _| Sent::Open(ttl)),
        context: Box::new(|ttl, _, at| Sent::Context(ttl, at)),
    }
}

/// The window point at the centre of the first hop's node.
fn first_hop_cursor(program: &GraphProgram<'_, Sent>, bounds: Rectangle) -> Point {
    let view = ViewState::default();
    let vp = program.viewport(bounds.size(), &view);
    let node = program
        .graph
        .layout
        .nodes
        .iter()
        .find(|n| !n.is_origin())
        .unwrap();
    vp.to_screen(program.graph.position(node, &program.clock))
}

fn published(action: Option<Action<Sent>>) -> Option<Sent> {
    action.and_then(|a| a.into_inner().0)
}

#[test]
fn a_press_and_release_on_a_hop_opens_it_but_a_drag_does_not() {
    let clock = MotionClock::new(Instant::now(), false);
    let graph = single_hop_graph(&clock);
    let program = recording(&graph, clock);
    let bounds = Rectangle::new(Point::new(50.0, 40.0), Size::new(600.0, 300.0));
    let local = first_hop_cursor(&program, bounds);
    let at = Point::new(bounds.x + local.x, bounds.y + local.y);
    let mut view = ViewState::default();
    let send = |view: &mut ViewState, event: mouse::Event, at: Point| {
        canvas::Program::<Sent>::update(
            &program,
            view,
            &Event::Mouse(event),
            bounds,
            Cursor::Available(at),
        )
    };

    send(&mut view, mouse::Event::ButtonPressed(Button::Left), at);
    let click = send(&mut view, mouse::Event::ButtonReleased(Button::Left), at);
    assert_eq!(published(click), Some(Sent::Open(1)));
    assert_eq!(view.pan, Vector::ZERO);

    send(&mut view, mouse::Event::ButtonPressed(Button::Left), at);
    let moved = Point::new(at.x + 30.0, at.y);
    send(
        &mut view,
        mouse::Event::CursorMoved { position: moved },
        moved,
    );
    let drag = send(&mut view, mouse::Event::ButtonReleased(Button::Left), moved);
    assert_eq!(published(drag), None);
    assert_eq!(view.pan, Vector::new(30.0, 0.0));
}

#[test]
fn a_right_press_on_a_hop_asks_for_its_menu_and_elsewhere_resets_the_view() {
    let clock = MotionClock::new(Instant::now(), false);
    let graph = single_hop_graph(&clock);
    let program = recording(&graph, clock);
    let bounds = Rectangle::new(Point::new(50.0, 40.0), Size::new(600.0, 300.0));
    let local = first_hop_cursor(&program, bounds);
    let at = Point::new(bounds.x + local.x, bounds.y + local.y);
    let mut view = ViewState {
        pan: Vector::new(5.0, 5.0),
        ..ViewState::default()
    };
    let send = |view: &mut ViewState, at: Point| {
        canvas::Program::<Sent>::update(
            &program,
            view,
            &Event::Mouse(mouse::Event::ButtonPressed(Button::Right)),
            bounds,
            Cursor::Available(at),
        )
    };

    let menu = published(send(&mut view, at));
    assert_eq!(menu, Some(Sent::Context(1, at)));
    assert_eq!(view.pan, Vector::new(5.0, 5.0), "the view is kept");

    let empty = Point::new(bounds.x + 2.0, bounds.y + 2.0);
    assert_eq!(published(send(&mut view, empty)), None);
    assert_eq!(view.pan, Vector::ZERO);
}

/// A settled graph whose only hop is lossy enough to carry a danger pulse.
fn danger_graph(clock: &MotionClock) -> PathGraph {
    let mut graph = PathGraph::new();
    graph.set_layout(compute_path_layout(&[hop(1, 80.0)], None, None), clock);
    assert!(graph.has_danger_edges());
    graph
}

/// The redraw the graph canvas asks its window for when that window redraws at `at`.
fn pulse_redraw(
    graph: &PathGraph,
    clock: MotionClock,
    view: &mut ViewState,
    at: Instant,
    gate: ScrollGate,
) -> Option<iced::window::RedrawRequest> {
    let program = silent(graph, clock);
    let event = Event::Window(iced::window::Event::RedrawRequested(at));
    program
        .pace_pulses(view, &event, gate)
        .map(|action| action.into_inner().1)
}

#[test]
fn danger_pulses_ask_the_canvas_window_for_frames_not_the_app() {
    let t0 = Instant::now();
    let clock = MotionClock::new(t0, false);
    let graph = danger_graph(&clock);
    assert!(
        !graph.needs_frames(&clock),
        "a settled lossy path must not hold an app frame subscription"
    );

    let mut view = ViewState::default();
    let pace = FramePace::for_chart().interval();
    for step in 0..3u32 {
        let at = t0 + pace * step;
        assert_eq!(
            pulse_redraw(&graph, clock, &mut view, at, OPEN),
            Some(iced::window::RedrawRequest::At(at + pace)),
            "every redraw schedules the next one on the same window"
        );
        assert_eq!(
            view.paced.clock(&clock).now(),
            at,
            "the pulse is drawn at the redraw's time, ahead of the app clock"
        );
    }

    let calm = {
        let mut graph = PathGraph::new();
        graph.set_layout(compute_path_layout(&[hop(1, 0.0)], None, None), &clock);
        graph
    };
    assert_eq!(
        pulse_redraw(&calm, clock, &mut ViewState::default(), t0, OPEN),
        None,
        "a loss-free path asks for nothing"
    );
}

#[test]
fn reduced_motion_stops_paced_pulses() {
    let t0 = Instant::now();
    let graph = danger_graph(&MotionClock::new(t0, false));
    let reduced = MotionClock::new(t0, true);
    assert!(!graph.needs_frames(&reduced));
    assert_eq!(
        pulse_redraw(&graph, reduced, &mut ViewState::default(), t0, OPEN),
        None
    );
}

#[test]
fn paced_pulses_stop_while_the_main_window_is_away_but_ignore_smooth_scroll() {
    let t0 = Instant::now();
    let clock = MotionClock::new(t0, false);
    let graph = danger_graph(&clock);
    let redraw = |gate| pulse_redraw(&graph, clock, &mut ViewState::default(), t0, gate);
    for away in [
        ScrollGate {
            main_shown: false,
            ..OPEN
        },
        ScrollGate {
            focused: false,
            ..OPEN
        },
        ScrollGate {
            effects_off: true,
            ..OPEN
        },
    ] {
        assert_eq!(redraw(away), None, "{away:?}");
    }
    assert!(redraw(ScrollGate {
        smooth_scroll: false,
        ..OPEN
    })
    .is_some());
}

#[test]
fn a_new_layout_still_eases_on_app_frames_until_it_settles() {
    let t0 = Instant::now();
    let clock = MotionClock::new(t0, false);
    let mut graph = danger_graph(&clock);
    graph.set_layout(compute_path_layout(&[hop(1, 0.0)], None, None), &clock);
    assert!(graph.needs_frames(&clock));
    assert!(!graph.needs_frames(&MotionClock::new(t0 + Duration::from_secs(2), false)));
}

#[test]
fn dragging_pans_the_view_and_right_click_resets_it() {
    let clock = MotionClock::new(Instant::now(), false);
    let mut graph = PathGraph::new();
    graph.set_layout(compute_path_layout(&[hop(1, 0.0)], None, None), &clock);
    let program = silent(&graph, clock);
    let bounds = Rectangle::new(Point::new(50.0, 40.0), Size::new(600.0, 300.0));
    let mut view = ViewState::default();
    let send = |view: &mut ViewState, event: mouse::Event, at: Point| {
        canvas::Program::<()>::update(
            &program,
            view,
            &Event::Mouse(event),
            bounds,
            Cursor::Available(at),
        )
    };

    send(
        &mut view,
        mouse::Event::ButtonPressed(Button::Left),
        Point::new(150.0, 100.0),
    );
    let before = program.viewport(bounds.size(), &view);
    let moved = send(
        &mut view,
        mouse::Event::CursorMoved {
            position: Point::new(200.0, 140.0),
        },
        Point::new(200.0, 140.0),
    );
    assert!(moved.is_some(), "a drag requests a redraw");
    assert_eq!(view.pan, Vector::new(50.0, 40.0));
    let after = program.viewport(bounds.size(), &view);
    assert_eq!(after.offset.x - before.offset.x, 50.0);
    assert_eq!(after.offset.y - before.offset.y, 40.0);

    send(
        &mut view,
        mouse::Event::ButtonReleased(Button::Left),
        Point::new(200.0, 140.0),
    );
    assert!(view.drag.is_none());
    assert_eq!(view.pan, Vector::new(50.0, 40.0));

    send(
        &mut view,
        mouse::Event::ButtonPressed(Button::Right),
        Point::new(200.0, 140.0),
    );
    assert_eq!(view.pan, Vector::ZERO);
}

fn single_hop_graph(clock: &MotionClock) -> PathGraph {
    let mut graph = PathGraph::new();
    graph.set_layout(compute_path_layout(&[hop(1, 0.0)], None, None), clock);
    graph
}

fn texts(lines: &[(String, TipTone)]) -> Vec<&str> {
    lines.iter().map(|(t, _)| t.as_str()).collect()
}

#[test]
fn the_origin_tooltip_explains_the_start_of_the_trace() {
    let layout = compute_path_layout(&[hop(1, 0.0)], None, None);
    let origin = layout.nodes.iter().find(|n| n.is_origin()).unwrap();
    let lines = tooltip_lines(origin);
    assert_eq!(texts(&lines), ["This device", "Where every trace starts"]);
}

#[test]
fn a_hop_tooltip_lists_its_measurements_and_the_blamed_hop_says_so() {
    let blamed = HopRef {
        ttl: 1,
        address: None,
        enrichment: None,
    };
    let layout = compute_path_layout(&[hop(1, 80.0)], Some(&blamed), None);
    let node = layout.nodes.iter().find(|n| !n.is_origin()).unwrap();
    let lines = tooltip_lines(node);
    let rows = texts(&lines);
    assert_eq!(rows[0], "Hop 1");
    assert!(rows.iter().any(|r| r.starts_with("Address  10.0.0.1")));
    assert!(rows.iter().any(|r| r.starts_with("Loss     80")));
    assert!(rows.iter().any(|r| r.starts_with("Jitter   ")));
    assert_eq!(
        lines.last(),
        Some(&(
            "Likely cause of the latest problem".to_owned(),
            TipTone::Danger
        ))
    );
    let size = tooltip_size(&lines);
    assert!(size.height > lines.len() as f32 * TIP_LINE_H);
}

#[test]
fn hovering_a_node_publishes_once_and_leaving_clears_it() {
    let clock = MotionClock::new(Instant::now(), false);
    let graph = single_hop_graph(&clock);
    let program = silent(&graph, clock);
    let bounds = Rectangle::new(Point::ORIGIN, Size::new(600.0, 300.0));
    let mut view = ViewState::default();
    let vp = program.viewport(bounds.size(), &view);
    let origin = &graph.layout().nodes[0];
    let over = vp.to_screen(Point::new(origin.x, origin.y));
    let mut send = |event: mouse::Event, at: Point| {
        canvas::Program::<()>::update(
            &program,
            &mut view,
            &Event::Mouse(event),
            bounds,
            Cursor::Available(at),
        )
    };
    let moved = |position| mouse::Event::CursorMoved { position };

    assert!(send(moved(over), over).is_some());
    assert_eq!(graph.hover().map(|h| h.node), Some(origin.id.clone()));
    assert!(
        send(moved(over), over).is_none(),
        "an unchanged hover asks for nothing"
    );

    send(mouse::Event::ButtonPressed(Button::Left), over);
    assert!(graph.hover().is_none(), "a drag hides the details");

    send(mouse::Event::ButtonReleased(Button::Left), over);
    send(moved(over), over);
    assert!(graph.hover().is_some());
    assert!(send(mouse::Event::CursorLeft, over).is_some());
    assert!(graph.hover().is_none());
}

#[test]
fn fitting_keeps_a_readable_scale_and_starts_long_paths_at_the_origin() {
    let content = Rectangle::new(Point::new(-100.0, -60.0), Size::new(6_800.0, 120.0));
    let vp = Viewport::fit(Size::new(900.0, 340.0), content);
    assert_eq!(vp.scale, MIN_FIT_SCALE);
    assert!((vp.to_screen(Point::new(-100.0, 0.0)).x).abs() < 1e-3);

    let small = Rectangle::new(Point::new(-100.0, -60.0), Size::new(400.0, 120.0));
    let vp = Viewport::fit(Size::new(900.0, 340.0), small);
    assert_eq!(vp.scale, 1.0);
    let world = Point::new(10.0, 20.0);
    let back = vp.to_world(vp.to_screen(world));
    assert!((back.x - world.x).abs() < 1e-3 && (back.y - world.y).abs() < 1e-3);
}
