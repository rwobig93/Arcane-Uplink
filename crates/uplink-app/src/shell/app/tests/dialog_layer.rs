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
