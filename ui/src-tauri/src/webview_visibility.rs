//! Keeps a window's Win32 visibility and its WebView2 controller visibility
//! in lockstep (item 7-1). `WebviewWindow::hide()` only hides the Win32
//! window; on Windows, WebView2 keeps compositing and painting underneath
//! regardless (18-24% of one core, mostly GPU + renderer, measured for the
//! main window hidden to the tray) unless
//! `ICoreWebView2Controller::SetIsVisible(false)` is told about it too.
//! [`WindowVisibility::hide`] / [`WindowVisibility::show`] replace direct
//! `window.hide()` / `window.show()` calls everywhere a window is hidden to
//! (or restored from) the tray, close-to-tray, or a widget toggle.
//!
//! `WebviewWindow::with_webview` queues its closure to run on the main
//! thread rather than calling in synchronously - in that respect it behaves
//! like `show`/`hide` themselves, which dispatch through the same
//! windowing-runtime queue rather than acting immediately. Ordering between
//! them is therefore just submission order on that shared queue:
//! - hide: tell WebView2 to stop painting first, then hide the Win32 window,
//!   so nothing is left compositing into a window nobody can see.
//! - show: show the Win32 window first, then tell WebView2 to resume
//!   painting, so the window is already on screen before the controller is
//!   told it is visible again.
//!
//! Linux's webkit2gtk backend has no equivalent controller-visibility
//! switch, so only the window call applies there.

use tauri::WebviewWindow;

/// Routes a window's show/hide through its WebView2 controller too
/// (Windows only; a plain window call elsewhere). Stateless by design - see
/// the module doc for why hide/show order the two calls differently.
pub struct WindowVisibility;

impl WindowVisibility {
    /// Hides `window`. Tells WebView2 to stop painting before hiding the
    /// Win32 window.
    pub fn hide(window: &WebviewWindow) {
        Self::set_webview_visible(window, false);
        let _ = window.hide();
    }

    /// Shows `window`. Shows the Win32 window before telling WebView2 to
    /// resume painting.
    pub fn show(window: &WebviewWindow) {
        let _ = window.show();
        Self::set_webview_visible(window, true);
    }

    #[cfg(windows)]
    fn set_webview_visible(window: &WebviewWindow, visible: bool) {
        // `with_webview` hands the controller to a closure that runs on the
        // main thread; errors (no webview, main thread gone) are not
        // actionable here and are dropped like every other window call in
        // this module.
        let _ = window.with_webview(move |webview| {
            // SAFETY: `SetIsVisible` is a COM call on the WebView2
            // controller `with_webview` hands back, run on the main thread
            // as `with_webview` requires.
            unsafe {
                let _ = webview.controller().SetIsVisible(visible);
            }
        });
    }

    #[cfg(not(windows))]
    fn set_webview_visible(_window: &WebviewWindow, _visible: bool) {}
}
