//! "On desktop" widget layer for Windows (item 6-15): the widget always stays
//! below every application window. It is a stacking choice, not wallpaper
//! embedding - there is no WorkerW or Progman reparenting.
//!
//! How it works, all written in-house on the `windows` crate:
//! - `attach` adds `WS_EX_NOACTIVATE` (clicks never bring the widget forward)
//!   and `WS_EX_TOOLWINDOW` (keeps it out of Alt+Tab), clears
//!   `WS_EX_APPWINDOW`, and moves it to `HWND_BOTTOM`.
//! - A window subclass (`SetWindowSubclass`) keeps it there:
//!   - `WM_WINDOWPOSCHANGING` rewrites any z-order change to `HWND_BOTTOM`
//!     (moves and resizes that carry `SWP_NOZORDER` pass untouched).
//!   - `WM_MOUSEACTIVATE` returns `MA_NOACTIVATE`.
//!   - `WM_STYLECHANGING` re-applies the extended-style bits, because tao
//!     rewrites `GWL_EXSTYLE` from its own flags on show, hide and similar
//!     calls.
//! - The original values of the managed extended-style bits are stored in a
//!   window property (`SetPropW`), so per-window state lives with the window
//!   itself and dies with it (no global map that could go stale when an HWND
//!   value is reused). `GetWindowSubclass` is avoided on purpose: only
//!   comctl32 v6 exports it by name, and binaries without the common-controls
//!   manifest (e.g. test executables) would fail to load.
//! - `detach` removes the subclass and restores the managed extended-style
//!   bits to their original values. Z-order is left as is; the next mode
//!   (e.g. always on top) sets its own.
//!
//! Threading: comctl32 subclassing only works from the thread that owns the
//! window, so every native call runs on the UI thread through
//! `run_on_main_thread`. Tauri runs that inline when the caller already is
//! the UI thread; otherwise the caller blocks until the UI thread has run it.
//! `WidgetManager` never holds its state lock across `set_layer`, so the UI
//! thread cannot be waiting on the caller.
//!
//! Win+D (show desktop): Windows raises the desktop above every normal
//! window, so an "on desktop" widget is covered along with the apps and
//! comes back when Win+D is pressed again or any app window is restored.
//! Staying visible there would mean lifting the widget above the desktop
//! window, which breaks the "always below applications" rule, so it is not
//! done. Win+M (minimise all) leaves the widget visible because tool windows
//! are not minimised.
//!
//! Input: the widget still receives mouse clicks, drags and resizes, but it
//! never takes keyboard focus from a click.

use std::ffi::c_void;
use std::sync::{mpsc, Arc};

use tauri::WebviewWindow;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetPropW, GetWindowLongPtrW, RemovePropW, SetPropW, SetWindowLongPtrW, SetWindowPos,
    GWL_EXSTYLE, HWND_BOTTOM, MA_NOACTIVATE, SET_WINDOW_POS_FLAGS, STYLESTRUCT, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WINDOWPOS, WM_MOUSEACTIVATE,
    WM_NCDESTROY, WM_STYLECHANGING, WM_WINDOWPOSCHANGING, WS_EX_APPWINDOW, WS_EX_DLGMODALFRAME,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

use super::desktop::{DesktopLayer, ModeAvailability};

pub fn layer() -> Arc<dyn DesktopLayer> {
    Arc::new(WindowsDesktopLayer)
}

/// [`DesktopLayer`] for Windows. Stateless: the per-window state is kept in
/// a property on the window itself.
pub struct WindowsDesktopLayer;

impl DesktopLayer for WindowsDesktopLayer {
    fn availability(&self) -> ModeAvailability {
        ModeAvailability::available()
    }

    fn attach(&self, window: &WebviewWindow) -> Result<(), String> {
        let raw = raw_hwnd(window)?;
        on_ui_thread(window, move || BottomLayerWindow::from_raw(raw).attach())
    }

    fn detach(&self, window: &WebviewWindow) -> Result<(), String> {
        let raw = raw_hwnd(window)?;
        on_ui_thread(window, move || BottomLayerWindow::from_raw(raw).detach())
    }
}

/// Tauri hands out its own `windows` version's `HWND`; carry it across
/// threads (and crate versions) as the raw handle value.
fn raw_hwnd(window: &WebviewWindow) -> Result<isize, String> {
    window
        .hwnd()
        .map(|hwnd| hwnd.0 as isize)
        .map_err(|err| format!("could not get the widget window handle: {err}"))
}

/// Runs `task` on the UI thread and waits for its result.
fn on_ui_thread<T, F>(window: &WebviewWindow, task: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    let (tx, rx) = mpsc::sync_channel(1);
    window
        .run_on_main_thread(move || {
            let _ = tx.send(task());
        })
        .map_err(|err| format!("could not reach the UI thread: {err}"))?;
    rx.recv()
        .map_err(|_| "the UI thread dropped the desktop layer request".to_string())?
}

/// Pure rules for the bottom layer, kept free of Win32 calls so they can be
/// unit-tested.
struct BottomLayerRules;

impl BottomLayerRules {
    /// Extended-style bits set while attached.
    const ADDED: u32 = WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0;
    /// Extended-style bits cleared while attached (`WS_EX_APPWINDOW` would
    /// force the window back into Alt+Tab).
    const REMOVED: u32 = WS_EX_APPWINDOW.0;
    /// Every bit this layer touches; `detach` restores exactly these.
    const MANAGED: u32 = Self::ADDED | Self::REMOVED;

    fn attached_ex_style(style: u32) -> u32 {
        (style | Self::ADDED) & !Self::REMOVED
    }

    fn restored_ex_style(current: u32, original: u32) -> u32 {
        (current & !Self::MANAGED) | (original & Self::MANAGED)
    }

    /// Marks the stored state as present, so an original style without any
    /// managed bit is not mistaken for "not attached" (an absent property
    /// reads as 0). Any bit outside [`Self::MANAGED`] works.
    const ATTACHED_MARK: u32 = WS_EX_DLGMODALFRAME.0;

    /// Window-property value remembering the original managed bits.
    fn encode_state(original: u32) -> usize {
        ((original & Self::MANAGED) | Self::ATTACHED_MARK) as usize
    }

    /// The original managed bits when attached, `None` otherwise.
    fn decode_state(value: usize) -> Option<u32> {
        let value = value as u32;
        (value & Self::ATTACHED_MARK != 0).then_some(value & Self::MANAGED)
    }

    /// Adjusts a pending `WM_WINDOWPOSCHANGING` so the window stays at the
    /// bottom. Returns the new `(flags, insert_after)`.
    fn pinned_position(flags: u32, insert_after: isize) -> (u32, isize) {
        if flags & SWP_NOZORDER.0 != 0 {
            return (flags, insert_after);
        }
        (flags | SWP_NOACTIVATE.0, HWND_BOTTOM.0 as isize)
    }
}

/// Subclass id; unique per subclass procedure, so any constant works.
const SUBCLASS_ID: usize = 0x0615;
/// Window property holding [`BottomLayerRules::encode_state`].
const STATE_PROP: PCWSTR = w!("ArcaneUplink.WidgetDesktopLayer");

/// A window being moved into or out of the bottom layer. Must only be used
/// on the thread that owns the window.
struct BottomLayerWindow(HWND);

impl BottomLayerWindow {
    fn from_raw(raw: isize) -> Self {
        Self(HWND(raw as *mut c_void))
    }

    /// The original managed extended-style bits when attached, `None`
    /// otherwise.
    fn attached_original_style(&self) -> Option<u32> {
        // SAFETY: property read; an absent property or invalid HWND gives null.
        let value = unsafe { GetPropW(self.0, STATE_PROP) };
        BottomLayerRules::decode_state(value.0 as usize)
    }

    fn ex_style(&self) -> u32 {
        // SAFETY: reads a window long; the handle is validated by callers.
        unsafe { GetWindowLongPtrW(self.0, GWL_EXSTYLE) as u32 }
    }

    fn set_ex_style(&self, style: u32) {
        // SAFETY: writes a window long on a window owned by this thread.
        unsafe {
            SetWindowLongPtrW(self.0, GWL_EXSTYLE, style as _);
        }
    }

    fn attach(&self) -> Result<(), String> {
        if self.attached_original_style().is_some() {
            return Ok(());
        }
        let original = self.ex_style();
        let state = HANDLE(BottomLayerRules::encode_state(original) as *mut c_void);
        // SAFETY: property write on a window owned by this thread; removed on
        // detach or `WM_NCDESTROY`.
        unsafe { SetPropW(self.0, STATE_PROP, Some(state)) }
            .map_err(|err| format!("could not keep the widget below other windows: {err}"))?;
        // SAFETY: called on the owning (UI) thread; the procedure is a
        // `'static` fn and removes itself on `WM_NCDESTROY`.
        let subclassed =
            unsafe { SetWindowSubclass(self.0, Some(bottom_layer_proc), SUBCLASS_ID, 0) };
        if !subclassed.as_bool() {
            // SAFETY: drops the property set above.
            let _ = unsafe { RemovePropW(self.0, STATE_PROP) };
            return Err("could not keep the widget below other windows".to_string());
        }
        self.set_ex_style(BottomLayerRules::attached_ex_style(original));
        if self.ex_style() & BottomLayerRules::ADDED != BottomLayerRules::ADDED {
            let _ = self.detach();
            return Err("could not change the widget window style".to_string());
        }
        // SAFETY: repositions a window owned by this thread.
        let placed = unsafe {
            SetWindowPos(
                self.0,
                Some(HWND_BOTTOM),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            )
        };
        if let Err(err) = placed {
            let _ = self.detach();
            return Err(format!(
                "could not move the widget below other windows: {err}"
            ));
        }
        Ok(())
    }

    fn detach(&self) -> Result<(), String> {
        let Some(original) = self.attached_original_style() else {
            return Ok(());
        };
        // SAFETY: removes our own subclass on the owning thread.
        let removed = unsafe { RemoveWindowSubclass(self.0, Some(bottom_layer_proc), SUBCLASS_ID) };
        if !removed.as_bool() {
            return Err("could not release the widget from the desktop layer".to_string());
        }
        // SAFETY: drops our property from a window owned by this thread.
        let _ = unsafe { RemovePropW(self.0, STATE_PROP) };
        self.set_ex_style(BottomLayerRules::restored_ex_style(
            self.ex_style(),
            original,
        ));
        // SAFETY: refreshes the frame of a window owned by this thread.
        unsafe {
            SetWindowPos(
                self.0,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            )
        }
        .map_err(|err| format!("could not refresh the widget window: {err}"))
    }
}

/// Subclass procedure installed while a widget is in the bottom layer.
unsafe extern "system" fn bottom_layer_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _ref_data: usize,
) -> LRESULT {
    match msg {
        WM_WINDOWPOSCHANGING => {
            // SAFETY: for this message lParam points to a writable WINDOWPOS.
            if let Some(pos) = unsafe { (lparam.0 as *mut WINDOWPOS).as_mut() } {
                let (flags, insert_after) =
                    BottomLayerRules::pinned_position(pos.flags.0, pos.hwndInsertAfter.0 as isize);
                pos.flags = SET_WINDOW_POS_FLAGS(flags);
                pos.hwndInsertAfter = HWND(insert_after as *mut c_void);
            }
        }
        // wParam carries the signed GWL index.
        WM_STYLECHANGING if wparam.0 as i32 == GWL_EXSTYLE.0 => {
            // SAFETY: for this message lParam points to a writable STYLESTRUCT.
            if let Some(styles) = unsafe { (lparam.0 as *mut STYLESTRUCT).as_mut() } {
                styles.styleNew = BottomLayerRules::attached_ex_style(styles.styleNew);
            }
        }
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_NCDESTROY => {
            // SAFETY: the window is going away; drop our subclass and
            // property with it.
            unsafe {
                let _ = RemoveWindowSubclass(hwnd, Some(bottom_layer_proc), id);
                let _ = RemovePropW(hwnd, STATE_PROP);
            }
        }
        _ => {}
    }
    // SAFETY: forwards to the next procedure in the subclass chain.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, SendMessageW, HWND_TOP, MA_ACTIVATE, WINDOW_EX_STYLE,
        WS_EX_LAYERED, WS_POPUP,
    };

    const BOTTOM: isize = 1;

    #[test]
    fn attaching_adds_noactivate_and_toolwindow_and_drops_appwindow() {
        let style = WS_EX_APPWINDOW.0 | WS_EX_LAYERED.0;
        let attached = BottomLayerRules::attached_ex_style(style);
        assert_eq!(
            attached,
            WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_LAYERED.0
        );
    }

    #[test]
    fn restoring_puts_back_only_the_managed_bits() {
        let original = WS_EX_APPWINDOW.0;
        // A foreign bit changed while attached must survive the restore.
        let current = BottomLayerRules::attached_ex_style(original) | WS_EX_LAYERED.0;
        assert_eq!(
            BottomLayerRules::restored_ex_style(current, original),
            WS_EX_APPWINDOW.0 | WS_EX_LAYERED.0
        );
    }

    #[test]
    fn restoring_keeps_bits_the_window_already_had() {
        let original = WS_EX_TOOLWINDOW.0;
        let current = BottomLayerRules::attached_ex_style(original);
        assert_eq!(
            BottomLayerRules::restored_ex_style(current, original),
            WS_EX_TOOLWINDOW.0
        );
    }

    #[test]
    fn stored_state_round_trips_even_without_managed_bits() {
        for original in [0, WS_EX_APPWINDOW.0 | WS_EX_LAYERED.0, u32::MAX] {
            let decoded = BottomLayerRules::decode_state(BottomLayerRules::encode_state(original));
            assert_eq!(decoded, Some(original & BottomLayerRules::MANAGED));
        }
        assert_eq!(BottomLayerRules::decode_state(0), None);
    }

    #[test]
    fn z_order_changes_are_forced_to_the_bottom_without_activation() {
        let top = HWND_TOP.0 as isize;
        let (flags, after) = BottomLayerRules::pinned_position(SWP_NOMOVE.0, top);
        assert_eq!(after, BOTTOM);
        assert_eq!(flags, SWP_NOMOVE.0 | SWP_NOACTIVATE.0);
    }

    #[test]
    fn moves_without_z_order_change_pass_untouched() {
        let flags = SWP_NOZORDER.0 | SWP_NOSIZE.0;
        assert_eq!(BottomLayerRules::pinned_position(flags, 42), (flags, 42));
    }

    /// Item 14-18: the full-strip widget's double-click "expand"/"restore"
    /// toggle (`WidgetFrame.tsx`) moves and resizes the window twice in a
    /// row via Tauri's `set_position`/`set_size` - which always carries
    /// `SWP_NOZORDER` (Tauri never intends to change z-order on a plain
    /// move/resize). No prior test exercised that exact two-step sequence
    /// while pinned to the desktop layer; this pins down that neither the
    /// expand move/resize nor the restore move/resize is ever redirected to
    /// `HWND_BOTTOM` or gains `SWP_NOACTIVATE` - only genuine z-order changes
    /// (no `SWP_NOZORDER`) are rewritten by this subclass, exactly the
    /// passthrough `moves_without_z_order_change_pass_untouched` already
    /// covers in isolation, exercised here as the real expand-then-restore
    /// pair.
    #[test]
    fn a_pinned_widgets_expand_then_restore_sequence_passes_every_move_and_resize_through() {
        // What `Window::set_position`/`set_size` actually send: no z-order
        // change requested (`SWP_NOZORDER`), each call touching only one of
        // move/size (`SWP_NOSIZE`/`SWP_NOMOVE`).
        let expand_move = SWP_NOZORDER.0 | SWP_NOSIZE.0;
        let expand_resize = SWP_NOZORDER.0 | SWP_NOMOVE.0;
        let restore_move = SWP_NOZORDER.0 | SWP_NOSIZE.0;
        let restore_resize = SWP_NOZORDER.0 | SWP_NOMOVE.0;
        let insert_after = HWND_TOP.0 as isize;

        for flags in [expand_move, expand_resize, restore_move, restore_resize] {
            assert_eq!(
                BottomLayerRules::pinned_position(flags, insert_after),
                (flags, insert_after),
                "a widget pinned to the desktop layer must never have its expand/restore \
                 move or resize redirected to HWND_BOTTOM or gain SWP_NOACTIVATE"
            );
        }
    }

    /// Real window round trip on this (owning) thread.
    #[test]
    fn attach_and_detach_round_trip_on_a_real_window() {
        // SAFETY: plain window lifecycle on the test thread, which owns it.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_APPWINDOW.0),
                w!("STATIC"),
                w!("uplink desktop layer test"),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
        }
        .expect("create test window");
        let window = BottomLayerWindow(hwnd);
        let mouse_activate =
            || unsafe { SendMessageW(hwnd, WM_MOUSEACTIVATE, None, None) }.0 as u32;

        window.attach().expect("attach");
        window.attach().expect("attach is idempotent");
        assert_eq!(
            window.ex_style() & BottomLayerRules::MANAGED,
            BottomLayerRules::ADDED
        );
        assert_eq!(mouse_activate(), MA_NOACTIVATE);

        // Someone (tao) rewrites the extended style: the subclass re-applies it.
        window.set_ex_style(WS_EX_APPWINDOW.0);
        assert_eq!(
            window.ex_style() & BottomLayerRules::MANAGED,
            BottomLayerRules::ADDED
        );

        window.detach().expect("detach");
        window
            .detach()
            .expect("detach is a no-op when not attached");
        assert_eq!(
            window.ex_style() & BottomLayerRules::MANAGED,
            WS_EX_APPWINDOW.0
        );
        assert_eq!(mouse_activate(), MA_ACTIVATE);

        // SAFETY: destroys the window created above on the same thread.
        unsafe { DestroyWindow(hwnd) }.expect("destroy test window");
    }
}
