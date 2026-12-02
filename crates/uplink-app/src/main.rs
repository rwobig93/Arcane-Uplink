#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() -> iced::Result {
    if let Err(error) = uplink_core::dll_search::harden() {
        eprintln!("uplink-ui: DLL search-order hardening failed: {error}");
    }
    uplink_app::shell::app::run()
}
