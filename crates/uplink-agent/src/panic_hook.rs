//! Records every panic (thread, message, location, backtrace) in the log and
//! the fatal log before the previous hook runs. Release builds use
//! `panic = "abort"`, so a panic on any thread ends the process right after
//! the hook returns and under a service manager stderr is discarded; the
//! non-blocking log appender may not flush in time, so the fatal log file is
//! written synchronously.

use std::path::PathBuf;

use crate::fatal_log;

/// Installs the hook. `log_dir` is where the fatal log is written, when known.
pub fn install(log_dir: Option<PathBuf>) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("non-string payload");
        let location = info
            .location()
            .map_or_else(|| "unknown location".to_owned(), ToString::to_string);
        let backtrace = std::backtrace::Backtrace::force_capture();
        let thread_name = thread.name().unwrap_or("<unnamed>");
        tracing::error!(thread = thread_name, %location, %backtrace, "PANIC: {message}");
        if let Some(dir) = &log_dir {
            let _ = fatal_log::append(
                dir,
                &format!("PANIC on thread '{thread_name}': {message} at {location}\n{backtrace}"),
            );
        }
        previous(info);
    }));
}
