//! `tray_spike` runs the interactive daemon; `tray_spike --self-test` drives a scripted run.

fn main() -> iced::Result {
    let self_test = std::env::args().any(|a| a == "--self-test");
    iced_tray_spike::app::State::run(self_test)
}
