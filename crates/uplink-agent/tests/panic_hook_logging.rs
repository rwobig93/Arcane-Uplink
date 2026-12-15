//! A panic must reach the fatal log with its location, thread and message:
//! release builds abort on panic and a service's stderr is discarded.

use uplink_agent::{fatal_log, panic_hook};

#[test]
fn a_panic_is_written_to_the_fatal_log_with_its_location() {
    let dir = tempfile::tempdir().expect("tempdir");
    panic_hook::install(Some(dir.path().to_path_buf()));

    let handle = std::thread::Builder::new()
        .name("panic-probe".into())
        .spawn(|| panic!("forced panic for the hook test"))
        .expect("spawn");
    assert!(handle.join().is_err());

    let log = std::fs::read_to_string(dir.path().join(fatal_log::FILE_NAME)).expect("fatal log");
    assert!(log.contains("PANIC on thread 'panic-probe'"), "{log}");
    assert!(log.contains("forced panic for the hook test"), "{log}");
    assert!(log.contains("panic_hook_logging.rs"), "{log}");
}
