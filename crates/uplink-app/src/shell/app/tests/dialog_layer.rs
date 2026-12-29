//! The action dialogs block the whole window and leave what they cover as it was.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use iced::advanced::widget::operation::{Operation, Scrollable};
use iced::advanced::widget::Id;
use iced::keyboard::key::Named;
use iced::widget::operation::AbsoluteOffset;
use iced::{Rectangle, Vector};

use super::*;
use crate::entity::{EntityTarget, EntityVerb, FlowMessage};
use crate::features::resources::storage::menu::StorageAction;
use crate::features::resources::{self, processes, storage, Tab};
use crate::features::settings;
use crate::kit::test_screen::{key_press, Screen, Survey};
use uplink_osops::path::LocalPath;

/// A file of the signed-in user. Deleting it needs no service, so its dialog can be confirmed.
struct OwnFile(PathBuf);

impl OwnFile {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name = format!(
            "uplink-dialog-layer-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        // Beside the test program: the temp folder of the Windows system account, which build
        // servers use, is a system folder whose files cannot be deleted.
        let path = std::env::current_exe().unwrap().with_file_name(name);
        std::fs::write(&path, b"x").unwrap();
        Self(path)
    }

    fn target(&self) -> EntityTarget {
        EntityTarget::Paths(vec![LocalPath::parse(self.0.to_str().unwrap()).unwrap()])
    }
}

impl Drop for OwnFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct Window {
    runtime: tokio::runtime::Runtime,
    app: App,
    screen: Screen,
    file: OwnFile,
}

impl Window {
    fn open(route: Route) -> Self {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = app(&runtime);
        app.ctx.main_visible = true;
        app.navigate(route);
        Self {
            runtime,
            app,
            screen: Screen::new(1000.0, 700.0),
            file: OwnFile::new(),
        }
    }

    fn update(&mut self, message: Message) {
        let _guard = self.runtime.enter();
        let _ = self.app.update(message);
    }

    /// Opens the dialog of the shown screen and returns the message that closes it.
    fn open_screen_dialog(&mut self) -> Message {
        let close = self
            .app
            .features
            .open_test_dialog(self.app.ctx.route, &mut self.app.ctx);
        Message::Feature(Box::new(close))
    }

    fn resources(&mut self, message: resources::Message) {
        self.update(Message::Feature(Box::new(FeatureMessage::Resources(
            message,
        ))));
    }

    fn show_tab(&mut self, tab: Tab) {
        let index = Tab::ALL.iter().position(|t| *t == tab).unwrap();
        self.resources(resources::Message::Tab(index));
    }

    fn open_shell_dialog(&mut self) {
        let target = self.file.target();
        let _ = self
            .app
            .entity_flow
            .open(&mut self.app.ctx, target, EntityVerb::DeletePermanently)
            .unwrap();
    }

    fn survey(&mut self) -> Survey {
        self.screen.survey(self.app.view(self.app.main))
    }

    fn tab(&mut self, backwards: bool) {
        self.screen.tab(self.app.view(self.app.main), backwards);
    }

    /// Walks all the way round in both directions and checks every stop is in the dialog.
    fn assert_focus_cycles_in_the_dialog(&mut self) {
        let before = self.survey();
        let stops = before.stops.len();
        assert!(stops >= 3, "close, tick box and Cancel: {stops}");
        let window = Rectangle::with_size(iced::Size::new(1000.0, 700.0));
        for bounds in &before.stops {
            // The sidebar and the page header lie outside the centred panel.
            assert!(bounds.x > 100.0 && window.contains(bounds.center()));
        }
        for i in 0..=stops {
            self.tab(false);
            assert_eq!(self.survey().focused, vec![i % stops], "forward {i}");
        }
        for i in 1..=stops {
            self.tab(true);
            let expected = (stops - i) % stops;
            assert_eq!(self.survey().focused, vec![expected], "backward {i}");
        }
    }
}

/// Scrolls everything as far down as `0`.
struct ScrollAll(f32);

impl Operation for ScrollAll {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn scrollable(
        &mut self,
        _: Option<&Id>,
        _: Rectangle,
        _: Rectangle,
        _: Vector,
        state: &mut dyn Scrollable,
    ) {
        state.scroll_to(AbsoluteOffset {
            x: None,
            y: Some(self.0),
        });
    }
}

#[test]
fn focus_cycles_inside_the_shell_dialog_in_both_directions() {
    // Not Settings: tests running at the same time change the process-wide window state that
    // enables its rounded corners switch, and with it the number of stops.
    let mut window = Window::open(Route::Events);
    let page = window.survey().stops.len();
    window.open_shell_dialog();
    window.assert_focus_cycles_in_the_dialog();
    window.update(Message::EntityFlow(FlowMessage::Cancel));
    assert_eq!(
        window.survey().stops.len(),
        page,
        "the page is usable again"
    );
}

#[test]
fn dialogs_opened_by_the_processes_and_storage_tabs_block_the_sidebar_too() {
    let mut window = Window::open(Route::Resources);
    let delete = EntityVerb::DeletePermanently;
    let process = resources::Message::Processes(processes::Message::Run {
        target: window.file.target(),
        verb: delete.clone(),
    });
    let storage = resources::Message::Storage(storage::Message::Menu(StorageAction::Run {
        target: window.file.target(),
        verb: delete,
    }));
    for (tab, open) in [(Tab::Processes, process), (Tab::Storage, storage)] {
        window.show_tab(tab);
        window.resources(open);
        assert!(window.app.ctx.entity_flow_open, "{tab:?}");
        window.assert_focus_cycles_in_the_dialog();

        // A press where the sidebar lies cancels through the backdrop instead of navigating.
        let view = window.app.view(window.app.main);
        let (_, messages) = window.screen.click(view, iced::Point::new(40.0, 200.0));
        assert_eq!(messages.len(), 1, "{messages:?}");
        for message in messages {
            window.update(message);
        }
        assert!(!window.app.ctx.entity_flow_open, "{tab:?}");
        assert_eq!(window.app.ctx.route, Route::Resources);
    }
}

/// Every screen that hands the shell a dialog of its own, on the tab that opens it.
fn screens() -> Vec<(Route, Option<FeatureMessage>)> {
    let settings = |tab| {
        let index = settings::Tab::ALL.iter().position(|t| *t == tab).unwrap();
        let message = FeatureMessage::Settings(settings::Message::Tab(index));
        (Route::Settings, Some(message))
    };
    let resources = |tab| {
        let index = Tab::ALL.iter().position(|t| *t == tab).unwrap();
        let message = FeatureMessage::Resources(resources::Message::Tab(index));
        (Route::Resources, Some(message))
    };
    vec![
        resources(Tab::Storage),
        resources(Tab::Temperatures),
        (Route::Network, None),
        (Route::Alerts, None),
        (Route::Installs, None),
        (Route::Reachability, None),
        (Route::Events, None),
        (Route::Widgets, None),
        settings(settings::Tab::Appearance),
        settings(settings::Tab::Data),
        settings(settings::Tab::Network),
        settings(settings::Tab::Service),
        settings(settings::Tab::Os),
    ]
}

#[test]
fn a_screen_dialog_blocks_the_sidebar_and_leaves_the_page_as_it_was() {
    let mut scrolled_pages = 0;
    for (index, (route, tab)) in screens().into_iter().enumerate() {
        let case = format!("case {index} {route:?}");
        let mut window = Window::open(route);
        window.screen = Screen::new(1000.0, 450.0);
        if let Some(message) = tab {
            window.update(Message::Feature(Box::new(message)));
        }
        // Once beforehand, so the data the dialog needs is on the page from the start.
        let close = window.open_screen_dialog();
        window.update(close);

        let closed = window.survey();
        window
            .screen
            .operate(window.app.view(window.app.main), ScrollAll(40.0));
        let scrolled = window.survey().scrolled;
        // The sidebar entries are the narrow stops at the left edge.
        let sidebar: Vec<Rectangle> = closed
            .stops
            .iter()
            .copied()
            .filter(|s| s.x < 24.0 && s.y > 40.0 && s.width < 260.0)
            .collect();
        assert!(!sidebar.is_empty(), "{case}");
        let opener = (0..closed.stops.len())
            .find_map(|_| {
                window.tab(false);
                let survey = window.survey();
                let at = *survey.focused.first()?;
                (survey.stops[at].x > 260.0 && survey.stops[at].y > 40.0).then_some(at)
            })
            .unwrap_or_else(|| panic!("{case}: no control on the page"));

        let close = window.open_screen_dialog();
        let open = window.survey();
        // A scrollable of the dialog follows those of the window.
        assert!(open.scrolled.starts_with(&scrolled), "{case}: {open:?}");
        assert!(!open.stops.is_empty(), "{case}");
        assert!(
            !open.stops.iter().any(|stop| sidebar.contains(stop)),
            "{case}: the sidebar takes focus"
        );
        for _ in 0..=open.stops.len() {
            window.tab(false);
            assert_eq!(window.survey().focused.len(), 1, "{case}");
        }
        window.update(close);
        let after = window.survey();
        assert_eq!(after.focused, [opener], "{case}: focus returns");
        assert_eq!(after.scrolled, scrolled, "{case}");
        scrolled_pages += usize::from(scrolled.iter().filter(|y| **y > 0.0).count() > 0);

        let _ = window.open_screen_dialog();
        let entry = sidebar[sidebar.len() - 1];
        let at = iced::Point::new(entry.x + 2.0, entry.center_y());
        let (_, messages) = window.screen.click(window.app.view(window.app.main), at);
        assert!(
            messages.iter().all(|m| matches!(m, Message::Feature(_))),
            "{case}: a press on the sidebar reached it: {messages:?}"
        );
    }
    assert!(scrolled_pages >= 5, "{scrolled_pages}");
}

/// A click on the themed title bar, at `x` in the 1000 wide test window.
fn click_title_bar(window: &mut Window, x: f32) -> Vec<String> {
    let at = iced::Point::new(x, 18.0);
    let (_, mut messages) = window.screen.click(window.app.view(window.app.main), at);
    let release = iced::Event::Mouse(iced::mouse::Event::ButtonReleased(
        iced::mouse::Button::Left,
    ));
    messages.extend(
        window
            .screen
            .send(window.app.view(window.app.main), release)
            .1,
    );
    messages.iter().map(|m| format!("{m:?}")).collect()
}

#[test]
fn an_open_dialog_leaves_the_title_bar_usable_by_mouse() {
    let shell_dialog = [(Route::Events, None)];
    let cases = screens().into_iter().chain(shell_dialog).enumerate();
    let shell_case = screens().len();
    for (index, (route, tab)) in cases {
        let case = format!("case {index} {route:?}");
        let mut window = Window::open(route);
        if let Some(message) = tab {
            window.update(Message::Feature(Box::new(message)));
        }
        if index == shell_case {
            window.open_shell_dialog();
        } else {
            let _ = window.open_screen_dialog();
        }
        for (x, expected) in [
            (300.0, "Chrome(Drag)"),
            (885.0, "Chrome(Minimize)"),
            (931.0, "Chrome(ToggleMaximize)"),
            (977.0, "Chrome(Close)"),
        ] {
            assert_eq!(click_title_bar(&mut window, x), [expected], "{case}");
        }
        for _ in 0..3 {
            window.tab(false);
            let survey = window.survey();
            let [at] = survey.focused[..] else {
                panic!("{case}: focus left the dialog: {survey:?}");
            };
            assert!(
                survey.stops[at].y > 36.0,
                "{case}: the title bar took focus"
            );
        }
    }
}

#[test]
fn with_the_system_title_bar_the_dialog_covers_the_whole_window() {
    let mut window = Window::open(Route::Events);
    window.app.ctx.ui.title_bar = crate::config::TitleBar::System;
    window.open_shell_dialog();
    // The top edge of the window is the backdrop, which cancels.
    let messages = click_title_bar(&mut window, 40.0);
    assert!(messages[0].starts_with("EntityFlow(Cancel"), "{messages:?}");
}

#[test]
fn the_title_bar_buttons_and_overview_tiles_work_from_the_keyboard() {
    let mut window = Window::open(Route::Overview);
    let stops = window.survey().stops;
    let mut pressed = Vec::new();
    // Once round and one more: the last stop leads back to the first.
    for i in 0..=stops.len() {
        window.tab(false);
        assert_eq!(window.survey().focused, [i % stops.len()]);
        let view = window.app.view(window.app.main);
        let (_, messages) = window.screen.send(view, key_press(Named::Enter, false));
        pressed.extend(messages.iter().map(|m| format!("{m:?}")));
    }
    for caption in [
        "Chrome(Minimize)",
        "Chrome(ToggleMaximize)",
        "Chrome(Close)",
    ] {
        assert!(
            pressed.iter().any(|m| m == caption),
            "{caption}: {pressed:?}"
        );
    }
    let opened = pressed
        .iter()
        .filter(|m| m.contains("Overview(Open("))
        .count();
    // Six tiles and the three "View all" links.
    assert!(opened >= 9, "{pressed:?}");
}

#[test]
fn enter_presses_nothing_under_the_dialog() {
    let mut window = Window::open(Route::Settings);
    window.tab(false);
    assert_eq!(window.survey().focused.len(), 1);
    window.open_shell_dialog();
    let view = window.app.view(window.app.main);
    let (_, messages) = window.screen.send(view, key_press(Named::Enter, false));
    assert!(messages.is_empty(), "{messages:?}");
}

#[test]
fn the_page_keeps_its_scroll_offset_while_a_dialog_opens_and_closes() {
    let mut window = Window::open(Route::Settings);
    let view = window.app.view(window.app.main);
    window.screen.operate(view, ScrollAll(40.0));
    let before = window.survey().scrolled;
    assert!(before.contains(&40.0), "the page scrolls: {before:?}");

    window.open_shell_dialog();
    let open = window.survey().scrolled;
    assert!(open.starts_with(&before), "{open:?} {before:?}");

    window.update(Message::EntityFlow(FlowMessage::Cancel));
    assert_eq!(window.survey().scrolled, before);
}
