#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() -> iced::Result {
    let hardening_failure = uplink_core::dll_search::harden().err();
    uplink_app::shell::app::run(hardening_failure)
}
