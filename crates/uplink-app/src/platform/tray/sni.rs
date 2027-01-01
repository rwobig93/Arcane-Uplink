//! The tray icon as a StatusNotifierItem on the session bus.
//!
//! `ksni` is only called from a thread of its own: starting and updating the item wait for the
//! tray host to answer, without a limit, and a host that hangs must not stall the UI.

use std::sync::mpsc::{self, RecvTimeoutError, SendError, Sender};
use std::thread;
use std::time::Duration;

use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::StandardItem;
use uplink_core::flatpak::Flatpak;
use uplink_host::hostlog::HostLog;
use uplink_host::startup::{TrayButton, TrayButtonState};

use super::bridge::{Bridge, BridgeEvent};
use super::menu::NativeRow;
use crate::platform::wayland_activation::ActivationToken;
use crate::shell::popup::{ScreenPoint, ScreenRect};

/// How long the UI thread waits to learn that the tray cannot start. A working session bus
/// answers in milliseconds.
const START_WAIT: Duration = Duration::from_millis(500);

#[derive(Debug, thiserror::Error)]
pub enum TrayError {
    #[error("the icon has {bytes} bytes for {width}x{height} pixels")]
    BadIcon {
        bytes: usize,
        width: u32,
        height: u32,
    },
    #[error("{0}")]
    Service(#[from] ksni::Error),
    #[error("cannot start the tray thread: {0}")]
    Thread(#[from] std::io::Error),
    #[error("the tray service has stopped")]
    Stopped,
}

/// An image in the format of the StatusNotifierItem specification.
#[derive(Debug, Clone)]
pub struct Icon(ksni::Icon);

impl Icon {
    pub fn from_rgba(mut rgba: Vec<u8>, width: u32, height: u32) -> Result<Self, TrayError> {
        let (Ok(w), Ok(h)) = (i32::try_from(width), i32::try_from(height)) else {
            return Err(TrayError::BadIcon {
                bytes: rgba.len(),
                width,
                height,
            });
        };
        if rgba.len() as u64 != u64::from(width) * u64::from(height) * 4 {
            return Err(TrayError::BadIcon {
                bytes: rgba.len(),
                width,
                height,
            });
        }
        for pixel in rgba.chunks_exact_mut(4) {
            pixel.rotate_right(1);
        }
        Ok(Self(ksni::Icon {
            width: w,
            height: h,
            data: rgba,
        }))
    }
}

enum Change {
    Icon(Option<Icon>),
    Tooltip(String),
    Menu(Vec<NativeRow>),
}

/// The item and its service thread. Dropping it ends the service without waiting for it.
pub struct TrayIcon {
    changes: Sender<Change>,
}

impl TrayIcon {
    /// Succeeds without a tray host, which may start later. A start that takes long also counts
    /// as success; [`BridgeEvent::Lost`] follows if it fails after all.
    pub fn start(id: &'static str, icon: Icon, tooltip: String) -> Result<Self, TrayError> {
        let item = Item {
            id,
            icon: Some(icon),
            tooltip,
            menu: Vec::new(),
            events: Box::new(Bridge::send),
        };
        let start = move || {
            item.assume_sni_available(true)
                // The sandbox only lets the app talk to the tray host, not own a name.
                .disable_dbus_name(Flatpak::is_active() || Snap::is_active())
                .spawn()
                .map_err(TrayError::from)
        };
        Self::run(start, START_WAIT, |error| {
            Bridge::send(BridgeEvent::Lost(error.to_string()));
        })
    }

    /// Runs `start` and then the service it returns on a new thread. `lost` learns of an end
    /// that the caller was not told about.
    fn run<S: Service>(
        start: impl FnOnce() -> Result<S, TrayError> + Send + 'static,
        wait: Duration,
        lost: impl FnOnce(TrayError) + Send + 'static,
    ) -> Result<Self, TrayError> {
        let (changes, inbox) = mpsc::channel::<Change>();
        // Without a buffer, a send only succeeds when the caller is still there to read it.
        let (started, outcome) = mpsc::sync_channel(0);
        thread::Builder::new()
            .name("tray".to_owned())
            .spawn(move || {
                let service = match start() {
                    Ok(service) => service,
                    Err(error) => {
                        if let Err(SendError(Err(error))) = started.send(Err(error)) {
                            lost(error);
                        }
                        return;
                    }
                };
                let _ = started.send(Ok(()));
                while let Ok(first) = inbox.recv() {
                    let changes = std::iter::once(first).chain(inbox.try_iter()).collect();
                    if !service.apply(changes) {
                        lost(TrayError::Stopped);
                        return;
                    }
                }
                service.stop();
            })?;
        match outcome.recv_timeout(wait) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => return Err(error),
            Err(RecvTimeoutError::Timeout) => {
                HostLog::record(format_args!("tray: the desktop is slow to answer"));
            }
            Err(RecvTimeoutError::Disconnected) => return Err(TrayError::Stopped),
        }
        Ok(Self { changes })
    }

    pub fn set_icon(&self, icon: Option<Icon>) -> Result<(), TrayError> {
        self.send(Change::Icon(icon))
    }

    pub fn set_tooltip(&self, tooltip: Option<String>) -> Result<(), TrayError> {
        self.send(Change::Tooltip(tooltip.unwrap_or_default()))
    }

    pub fn set_menu(&self, rows: Vec<NativeRow>) {
        // Fails only after the service ended, which the thread has already reported.
        let _ = self.send(Change::Menu(rows));
    }

    fn send(&self, change: Change) -> Result<(), TrayError> {
        self.changes.send(change).map_err(|_| TrayError::Stopped)
    }
}

/// What the tray thread needs from a running item.
trait Service {
    /// `false` when the service has ended.
    fn apply(&self, changes: Vec<Change>) -> bool;
    fn stop(self);
}

impl Service for Handle<Item> {
    fn apply(&self, changes: Vec<Change>) -> bool {
        self.update(|item| changes.into_iter().for_each(|change| item.apply(change)))
            .is_some()
    }

    fn stop(self) {
        self.shutdown().wait();
    }
}

struct Item {
    id: &'static str,
    icon: Option<Icon>,
    tooltip: String,
    menu: Vec<NativeRow>,
    events: Box<dyn Fn(BridgeEvent) + Send>,
}

impl Item {
    fn apply(&mut self, change: Change) {
        match change {
            Change::Icon(icon) => self.icon = icon,
            Change::Tooltip(tooltip) => self.tooltip = tooltip,
            Change::Menu(rows) => self.menu = rows,
        }
    }

    fn pixmaps(&self) -> Vec<ksni::Icon> {
        self.icon.iter().map(|icon| icon.0.clone()).collect()
    }

    fn click(&self, button: TrayButton, x: i32, y: i32, token: Option<String>) {
        (self.events)(BridgeEvent::Click {
            button,
            state: TrayButtonState::Up,
            position: ScreenPoint::new(x, y),
            // A tray host does not say where it drew the icon.
            rect: ScreenRect::new(0, 0, 0, 0),
            token: Self::token(token),
        });
    }

    fn token(sent: Option<String>) -> Option<ActivationToken> {
        let token = sent.and_then(ActivationToken::new);
        if token.is_some() {
            HostLog::record(format_args!("tray: click came with an activation token"));
        }
        token
    }

    fn menu_item(row: &NativeRow) -> ksni::MenuItem<Self> {
        match row {
            NativeRow::Separator => ksni::MenuItem::Separator,
            NativeRow::Item { id, label, enabled } => {
                let id = id.clone();
                StandardItem {
                    // A single underscore would mark an access key.
                    label: label.replace('_', "__"),
                    enabled: *enabled,
                    activate: Box::new(move |item: &mut Self, token| {
                        (item.events)(BridgeEvent::Menu {
                            id: id.clone(),
                            token: Self::token(token),
                        });
                    }),
                    ..Default::default()
                }
                .into()
            }
        }
    }
}

impl ksni::Tray for Item {
    fn id(&self) -> String {
        self.id.to_owned()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.pixmaps()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            icon_pixmap: self.pixmaps(),
            description: self.tooltip.clone(),
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        self.menu.iter().map(Self::menu_item).collect()
    }

    fn activate(&mut self, x: i32, y: i32, token: Option<String>) {
        self.click(TrayButton::Left, x, y, token);
    }

    fn secondary_activate(&mut self, x: i32, y: i32, token: Option<String>) {
        self.click(TrayButton::Middle, x, y, token);
    }
}

struct Snap;

impl Snap {
    fn is_active() -> bool {
        std::fs::read_to_string("/proc/self/cgroup").is_ok_and(|cgroups| Self::owns(&cgroups))
    }

    /// Whether `/proc/<pid>/cgroup` names a scope or service that snapd created.
    fn owns(cgroups: &str) -> bool {
        cgroups.lines().any(|line| {
            let mut fields = line.splitn(3, ':').skip(1);
            let (Some(controller), Some(path)) = (fields.next(), fields.next()) else {
                return false;
            };
            matches!(controller, "" | "freezer" | "name=systemd")
                && path
                    .rsplit('/')
                    .next()
                    .is_some_and(|unit| unit.starts_with("snap."))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ksni::Tray;
    use std::sync::mpsc::{Receiver, TryRecvError};

    const LONG: Duration = Duration::from_secs(20);

    fn item(menu: Vec<NativeRow>) -> (Item, Receiver<BridgeEvent>) {
        let (tx, rx) = mpsc::channel();
        let item = Item {
            id: "test",
            icon: Some(Icon::from_rgba(vec![1, 2, 3, 4], 1, 1).unwrap()),
            tooltip: "tip".to_owned(),
            menu,
            events: Box::new(move |event| tx.send(event).unwrap()),
        };
        (item, rx)
    }

    fn row(id: &str, label: &str, enabled: bool) -> NativeRow {
        NativeRow::Item {
            id: id.to_owned(),
            label: label.to_owned(),
            enabled,
        }
    }

    fn token(text: &str) -> Option<ActivationToken> {
        ActivationToken::new(text.to_owned())
    }

    #[test]
    fn rgba_becomes_argb_in_network_byte_order() {
        let icon = Icon::from_rgba(vec![1, 2, 3, 4, 5, 6, 7, 8], 2, 1)
            .unwrap()
            .0;
        assert_eq!((icon.width, icon.height), (2, 1));
        assert_eq!(icon.data, [4, 1, 2, 3, 8, 5, 6, 7]);
    }

    #[test]
    fn an_icon_with_the_wrong_number_of_bytes_is_refused() {
        for bytes in [0, 15, 17] {
            assert!(matches!(
                Icon::from_rgba(vec![0; bytes], 2, 2),
                Err(TrayError::BadIcon { .. })
            ));
        }
    }

    #[test]
    fn the_menu_keeps_order_separators_and_disabled_rows() {
        let (item, _) = item(vec![
            row("header:0:0", "Service: connected", false),
            NativeRow::Separator,
            row("entry:1", "a_b & c", true),
        ]);
        let menu = item.menu();
        let [ksni::MenuItem::Standard(header), ksni::MenuItem::Separator, ksni::MenuItem::Standard(entry)] =
            menu.as_slice()
        else {
            panic!("unexpected menu {menu:?}");
        };
        assert_eq!(header.label, "Service: connected");
        assert!(!header.enabled);
        assert_eq!(entry.label, "a__b & c");
        assert!(entry.enabled);
    }

    #[test]
    fn a_click_carries_its_button_position_and_token() {
        let (mut item, events) = item(Vec::new());
        item.activate(3, 4, Some("kwin-1".to_owned()));
        item.secondary_activate(5, 6, None);
        item.activate(7, 8, Some(String::new()));
        let click = |button, x, y, token| BridgeEvent::Click {
            button,
            state: TrayButtonState::Up,
            position: ScreenPoint::new(x, y),
            rect: ScreenRect::new(0, 0, 0, 0),
            token,
        };
        assert_eq!(
            events.try_iter().collect::<Vec<_>>(),
            [
                click(TrayButton::Left, 3, 4, token("kwin-1")),
                click(TrayButton::Middle, 5, 6, None),
                click(TrayButton::Left, 7, 8, None),
            ]
        );
    }

    #[test]
    fn a_menu_row_carries_its_id_and_token() {
        let (mut item, events) = item(vec![row("entry:1", "Open", true)]);
        let menu = item.menu();
        let [ksni::MenuItem::Standard(entry)] = menu.as_slice() else {
            panic!("unexpected menu {menu:?}");
        };
        (entry.activate)(&mut item, Some("kwin-2".to_owned()));
        assert_eq!(
            events.try_recv(),
            Ok(BridgeEvent::Menu {
                id: "entry:1".to_owned(),
                token: token("kwin-2"),
            })
        );
    }

    #[test]
    fn changes_reach_the_item() {
        let (mut item, _) = item(Vec::new());
        item.apply(Change::Tooltip("new".to_owned()));
        item.apply(Change::Menu(vec![NativeRow::Separator]));
        item.apply(Change::Icon(None));
        assert_eq!(item.tool_tip().description, "new");
        assert_eq!(item.menu().len(), 1);
        assert!(item.icon_pixmap().is_empty());
    }

    #[test]
    fn snap_processes_are_recognised_by_their_cgroup() {
        assert!(Snap::owns(
            "0::/user.slice/app.slice/snap.uplink.ui-1.scope\n"
        ));
        assert!(Snap::owns("1:name=systemd:/snap.uplink.ui.service\n"));
        assert!(!Snap::owns("0::/user.slice/snap.terminal/vte-1.scope\n"));
        assert!(!Snap::owns("4:memory:/snap.uplink.ui\nbroken\n"));
    }

    /// Reports what the tray thread does with it.
    struct Fake {
        alive: bool,
        log: Sender<&'static str>,
    }

    impl Service for Fake {
        fn apply(&self, _: Vec<Change>) -> bool {
            self.log.send("applied").unwrap();
            self.alive
        }

        fn stop(self) {
            self.log.send("stopped").unwrap();
        }
    }

    #[test]
    fn dropping_the_icon_stops_the_service() {
        let (log, seen) = mpsc::channel();
        let start = move || Ok(Fake { alive: true, log });
        let icon = TrayIcon::run(start, LONG, |_| panic!("not lost")).unwrap();
        icon.set_menu(Vec::new());
        assert_eq!(seen.recv_timeout(LONG), Ok("applied"));
        assert_eq!(seen.try_recv(), Err(TryRecvError::Empty));
        drop(icon);
        assert_eq!(seen.recv_timeout(LONG), Ok("stopped"));
    }

    #[test]
    fn a_failed_start_is_returned_and_not_reported_again() {
        let start = || Err::<Fake, _>(TrayError::Stopped);
        let started = TrayIcon::run(start, LONG, |_| panic!("already returned"));
        assert!(matches!(started, Err(TrayError::Stopped)));
    }

    #[test]
    fn a_start_that_hangs_does_not_hold_the_caller_and_its_failure_follows() {
        let (release, held) = mpsc::channel::<()>();
        let (lost, reported) = mpsc::channel();
        let start = move || {
            let _ = held.recv();
            Err::<Fake, _>(TrayError::Stopped)
        };
        let icon = TrayIcon::run(start, Duration::from_millis(1), move |error| {
            lost.send(error).unwrap();
        });
        assert!(icon.is_ok());
        assert!(matches!(reported.try_recv(), Err(TryRecvError::Empty)));
        release.send(()).unwrap();
        assert!(matches!(
            reported.recv_timeout(LONG),
            Ok(TrayError::Stopped)
        ));
    }

    #[test]
    fn a_service_that_ended_is_reported_as_lost() {
        let (log, _seen) = mpsc::channel();
        let (lost, reported) = mpsc::channel();
        let start = move || Ok(Fake { alive: false, log });
        let icon = TrayIcon::run(start, LONG, move |error| lost.send(error).unwrap()).unwrap();
        icon.set_menu(Vec::new());
        assert!(matches!(
            reported.recv_timeout(LONG),
            Ok(TrayError::Stopped)
        ));
    }
}
