//! Running with no window open: messages still reach the shell, and a hidden start on native
//! Wayland opens the main window only when it is asked for.

use std::cell::Cell;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::task::{Context, Poll};

use iced::futures::task::noop_waker_ref;
use iced::futures::StreamExt;
use iced_runtime::task::into_stream;
use iced_runtime::{window as window_runtime, Action};
use uplink_host::tray_settings::TraySettingsStore;

use super::*;
use crate::config::{TitleBar, UiConfig};
use crate::shell::rounded_surface::{Os, SurfaceState};
use crate::shell::startup::StartupState;

/// How long a task may stay silent before the event loop double stops waiting for it.
const QUIET: Duration = Duration::from_millis(300);

thread_local! {
    static TRAY_ATTEMPTS: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn tray_works(ctx: &mut AppCtx) {
    TRAY_ATTEMPTS.set(TRAY_ATTEMPTS.get() + 1);
    ctx.startup.set_tray_created(true);
}

fn tray_fails(ctx: &mut AppCtx) {
    TRAY_ATTEMPTS.set(TRAY_ATTEMPTS.get() + 1);
    ctx.startup.set_tray_created(false);
}

pub(super) const WAYLAND: HideStrategy = HideStrategy::CloseWindow;
pub(super) const ELSEWHERE: HideStrategy = HideStrategy::SetHidden;

/// What `iced::window::run` was asked to call with the window.
pub(super) type WindowCallback = Box<dyn FnOnce(&dyn iced::window::Window) + Send>;

/// Plays iced's event loop: tasks are polled at once with a waker that does nothing, and only a
/// task that is pending then runs on the runtime.
pub(super) struct EventLoop<'a> {
    runtime: &'a tokio::runtime::Runtime,
    pub(super) app: App,
    pub(super) open: HashSet<window::Id>,
    pub(super) opened: Vec<window::Id>,
    /// Windows a callback was meant for; callbacks run only when `on_callback` is set.
    pub(super) callbacks: Vec<window::Id>,
    pub(super) on_callback: Option<fn(WindowCallback)>,
    queue: VecDeque<Message>,
}

impl<'a> EventLoop<'a> {
    pub(super) fn start(
        runtime: &'a tokio::runtime::Runtime,
        args: &[&str],
        hide: HideStrategy,
        create_tray: fn(&mut AppCtx),
    ) -> Self {
        Self::start_with(runtime, args, hide, create_tray, |ctx| {
            ctx.tray_settings = None;
        })
    }

    fn start_with(
        runtime: &'a tokio::runtime::Runtime,
        args: &[&str],
        hide: HideStrategy,
        create_tray: fn(&mut AppCtx),
        prepare: impl FnOnce(&mut AppCtx),
    ) -> Self {
        TRAY_ATTEMPTS.set(0);
        let (app, boot) = {
            let _guard = runtime.enter();
            let mut ctx = AppCtx::detached(runtime.handle().clone());
            ctx.startup = StartupState::with_args(LaunchArgs::parse(args.iter().copied()));
            prepare(&mut ctx);
            launch(ctx, Session { hide, create_tray })
        };
        let mut this = Self {
            runtime,
            app,
            open: HashSet::new(),
            opened: Vec::new(),
            callbacks: Vec::new(),
            on_callback: None,
            queue: VecDeque::new(),
        };
        // iced hands the boot task to its runtime without polling it first.
        this.spawn(boot);
        this.drain();
        this
    }

    pub(super) fn send(&mut self, message: Message) {
        self.queue.push_back(message);
        self.drain();
    }

    fn drain(&mut self) {
        while let Some(message) = self.queue.pop_front() {
            let runtime = self.runtime;
            let guard = runtime.enter();
            let task = self.app.update(message);
            let Some(mut stream) = into_stream(task) else {
                continue;
            };
            let mut context = Context::from_waker(noop_waker_ref());
            loop {
                match stream.poll_next_unpin(&mut context) {
                    Poll::Ready(Some(action)) => {
                        assert!(
                            self.repaints() || !matches!(action, Action::Output(_)),
                            "the message would wait for an unrelated event"
                        );
                        self.run(action);
                    }
                    Poll::Ready(None) => break,
                    Poll::Pending => {
                        drop(guard);
                        self.finish(stream);
                        break;
                    }
                }
            }
        }
    }

    /// Whether a redraw wakes the loop: on Wayland an unfocused window may be minimised.
    fn repaints(&self) -> bool {
        match self.app.session.hide {
            HideStrategy::CloseWindow => self.app.main_focus.focused,
            HideStrategy::SetHidden => !self.open.is_empty(),
        }
    }

    fn spawn(&mut self, task: Task<Message>) {
        if let Some(stream) = into_stream(task) {
            self.finish(stream);
        }
    }

    fn finish(&mut self, mut stream: iced::futures::stream::BoxStream<'static, Action<Message>>) {
        let runtime = self.runtime;
        while let Ok(Some(action)) =
            runtime.block_on(async { tokio::time::timeout(QUIET, stream.next()).await })
        {
            self.run(action);
        }
    }

    fn run(&mut self, action: Action<Message>) {
        match action {
            Action::Output(message) => self.queue.push_back(message),
            Action::Window(window_runtime::Action::Open(id, _, opened)) => {
                self.open.insert(id);
                self.opened.push(id);
                let _ = opened.send(id);
            }
            Action::Window(window_runtime::Action::Close(id)) => {
                self.open.remove(&id);
            }
            Action::Window(window_runtime::Action::Run(id, callback)) => {
                self.callbacks.push(id);
                if let Some(run) = self.on_callback {
                    run(callback);
                }
            }
            _ => {}
        }
    }

    pub(super) fn assert_main_is_open_and_shown(&self) {
        assert!(self.app.ctx.main_visible);
        assert_eq!(
            self.app.windows.get(&self.app.main),
            Some(&WindowKind::Main)
        );
        assert!(self.open.contains(&self.app.main));
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("uplink-no-window-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A window created see-through whose surface alpha is not confirmed yet.
fn unconfirmed_rounded_surface() -> RoundedSurface {
    let config = UiConfig {
        rounded_corners: true,
        title_bar: TitleBar::Themed,
        ..UiConfig::default()
    };
    RoundedSurface::decide(
        Os::Linux,
        &config,
        true,
        Compositing::Composited,
        false,
        false,
    )
}

fn left_click() -> Message {
    Message::Tray(tray::Message::left_click(None))
}

pub(super) fn first_poll(app: &mut App, message: Message) -> Poll<Option<Action<Message>>> {
    let mut stream = into_stream(app.update(message)).expect("a task");
    stream.poll_next_unpin(&mut Context::from_waker(noop_waker_ref()))
}

#[test]
fn a_task_is_pending_on_its_first_poll_only_while_no_window_is_open() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut app = app(&runtime);
    let _guard = runtime.enter();
    assert!(
        matches!(
            first_poll(&mut app, Message::ShowMain),
            Poll::Ready(Some(Action::Window(_)))
        ),
        "with a window the task runs at once"
    );
    app.windows.clear();
    assert!(first_poll(&mut app, Message::Navigate(Route::Settings)).is_pending());
    assert!(first_poll(&mut app, left_click()).is_pending());
}

#[test]
fn a_deferred_task_keeps_its_messages_in_order() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    // The empty batch absorbs the pending poll of the messages beside it.
    let inner = Task::batch([
        Task::batch([
            Task::done(Message::ShowMain),
            Task::done(Message::Navigate(Route::Alerts)),
        ]),
        Task::batch([]),
    ]);
    let mut stream = into_stream(run_through_the_event_loop(inner)).unwrap();
    let mut context = Context::from_waker(noop_waker_ref());
    assert!(stream.poll_next_unpin(&mut context).is_pending());
    let messages: Vec<_> = runtime.block_on(stream.collect());
    assert!(
        matches!(
            messages[..],
            [
                Action::Output(Message::ShowMain),
                Action::Output(Message::Navigate(Route::Alerts))
            ]
        ),
        "{messages:?}"
    );
}

#[test]
fn tray_notification_and_second_launch_open_the_window_when_none_is_open() {
    let requests: [(&str, Message, Route); 3] = [
        ("tray", left_click(), Route::Events),
        (
            "notification",
            Message::Notifications(notifications::Message::Activated(Some(Route::Alerts))),
            Route::Alerts,
        ),
        (
            "second launch",
            Message::SingleInstance(single_instance::Message::Request(
                single_instance::Request::Show(Some(Route::Network.into())),
            )),
            Route::Network,
        ),
    ];
    let runtime = tokio::runtime::Runtime::new().unwrap();
    for (from, request, route) in requests {
        let mut shell = EventLoop::start_with(&runtime, &[], WAYLAND, tray_works, |ctx| {
            ctx.tray_settings = None;
            ctx.ui.click_target = crate::config::ClickTarget::Events;
        });
        shell.assert_main_is_open_and_shown();
        shell.send(Message::HideMain);
        assert!(shell.open.is_empty(), "{from}");

        shell.send(request);
        shell.assert_main_is_open_and_shown();
        assert_eq!(shell.opened.len(), 2, "{from}");
        assert_eq!(shell.app.ctx.route, route, "{from}");
    }
}

#[test]
fn a_hidden_start_on_wayland_opens_the_window_only_when_it_is_shown() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut shell = EventLoop::start(&runtime, &["--autostart"], WAYLAND, tray_works);
    assert!(shell.opened.is_empty());
    assert!(shell.app.windows.is_empty());
    assert!(!shell.app.ctx.main_visible);
    assert_eq!(TRAY_ATTEMPTS.get(), 1);
    assert!(!shell.app.main_surface_confirmed);

    shell.app.rounded = unconfirmed_rounded_surface();
    shell.send(left_click());
    shell.assert_main_is_open_and_shown();
    assert_eq!(shell.opened, [shell.app.main]);
    assert!(shell.app.main_surface_confirmed);
    assert_eq!(
        shell.app.rounded.state(),
        SurfaceState::Blocked,
        "the first window applies the observed surface alpha"
    );

    shell.app.rounded = unconfirmed_rounded_surface();
    shell.send(Message::HideMain);
    shell.send(Message::ShowMain);
    shell.assert_main_is_open_and_shown();
    assert_eq!(shell.opened.len(), 2);
    assert_eq!(
        shell.app.rounded.state(),
        SurfaceState::Live,
        "a later window does not apply it again"
    );
}

#[test]
fn a_hidden_start_on_wayland_without_a_tray_opens_the_window() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let shell = EventLoop::start(&runtime, &["--autostart"], WAYLAND, tray_fails);
    shell.assert_main_is_open_and_shown();
    assert_eq!(shell.opened.len(), 1);
    assert!(shell.app.main_surface_confirmed);
}

#[test]
fn a_normal_start_on_wayland_opens_and_shows_one_window() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let shell = EventLoop::start(&runtime, &[], WAYLAND, tray_works);
    shell.assert_main_is_open_and_shown();
    assert_eq!(shell.opened.len(), 1);
}

#[test]
fn a_relaunch_that_was_hidden_before_an_update_opens_no_window_on_wayland() {
    let dir = temp_dir("update");
    let store = Arc::new(TraySettingsStore::in_dir(&dir));
    store.set_hidden_at_update_exit(true);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let saved = Arc::clone(&store);
    let shell = EventLoop::start_with(&runtime, &[], WAYLAND, tray_works, |ctx| {
        ctx.tray_settings = Some(saved);
    });
    let consumed = !store.take_hidden_at_update_exit();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(shell.opened.is_empty());
    assert!(consumed, "the next launch shows the window again");
}

#[test]
fn a_hidden_start_elsewhere_still_creates_the_window_hidden() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    TRAY_ATTEMPTS.set(0);
    let (mut app, _boot) = {
        let _guard = runtime.enter();
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        ctx.tray_settings = None;
        ctx.startup = StartupState::with_args(LaunchArgs::parse(["--autostart"]));
        launch(
            ctx,
            Session {
                hide: ELSEWHERE,
                create_tray: tray_works,
            },
        )
    };
    let main = app.main;
    assert_eq!(app.windows.get(&main), Some(&WindowKind::Main));
    assert_eq!(TRAY_ATTEMPTS.get(), 0, "the tray waits for the window");

    let _guard = runtime.enter();
    let _ = app.update(Message::WindowOpened(main));
    assert_eq!(TRAY_ATTEMPTS.get(), 1);
    assert!(app.main_surface_confirmed);
    assert!(!app.ctx.main_visible);

    let _ = app.update(Message::ShowMain);
    assert_eq!(app.main, main);
    assert!(app.ctx.main_visible);
}

#[test]
fn a_restored_widget_may_be_the_first_window_of_a_hidden_start() {
    use uplink_host::widgets::{manager::NewWidget, WidgetMode};
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut shell = EventLoop::start_with(&runtime, &["--autostart"], WAYLAND, tray_works, |ctx| {
        ctx.tray_settings = None;
        let widget = NewWidget {
            kind: "full".into(),
            mode: WidgetMode::Window,
            width: 480.0,
            height: 48.0,
            min_size: None,
            settings: serde_json::Value::Null,
        };
        ctx.widgets.manager().add(widget).unwrap();
    });
    assert_eq!(shell.opened.len(), 1);
    assert!(matches!(
        shell.app.windows.get(&shell.opened[0]),
        Some(WindowKind::Widget(_))
    ));
    assert!(!shell.app.main_surface_confirmed);

    shell.send(Message::ShowMain);
    shell.assert_main_is_open_and_shown();
    assert_eq!(shell.opened.len(), 2);
    assert!(shell.app.main_surface_confirmed);
}

#[test]
fn a_window_hidden_before_it_reported_open_is_closed_and_not_shown() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut shell = EventLoop::start(&runtime, &["--autostart"], WAYLAND, tray_works);
    let _guard = runtime.enter();
    let _ = shell.app.update(Message::ShowMain);
    let id = shell.app.main;
    let _ = shell.app.update(Message::HideMain);

    let mut stream = into_stream(shell.app.update(Message::WindowOpened(id))).unwrap();
    let mut context = Context::from_waker(noop_waker_ref());
    assert!(stream.poll_next_unpin(&mut context).is_pending());
    assert!(matches!(
        stream.poll_next_unpin(&mut context),
        Poll::Ready(Some(Action::Window(window_runtime::Action::Close(closed)))) if closed == id
    ));
    assert!(!shell.app.ctx.main_visible);
    assert!(shell.app.windows.is_empty());
}
