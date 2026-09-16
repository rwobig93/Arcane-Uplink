//! Throwaway Tauri shell for spike 0-2. Its only job is to host the React
//! page under real WebView2/WebKitGTK and, once the in-page measurement
//! controller finishes its phases, persist the collected FPS/phase samples
//! to `results/run-<timestamp>.json` and hard-exit the process so an
//! unattended measurement run never blocks (per the spike's success
//! criteria - no user interaction required).

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

fn results_dir() -> PathBuf {
    // CARGO_MANIFEST_DIR = .../spikes/webview-render/src-tauri
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .expect("src-tauri has a parent dir")
        .join("results")
}

/// Invoked once from the page's measurement controller with the full JSON
/// blob of samples (fps/phase/cpu-hint timeline + run metadata). Writes it
/// to disk, then schedules an app exit so the process does not linger.
#[tauri::command]
fn finalize_run(app: tauri::AppHandle, payload: String) -> Result<String, String> {
    let dir = results_dir();
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let now = time::OffsetDateTime::now_utc();
    let format = time::format_description::parse(
        "[year]-[month]-[day]T[hour]-[minute]-[second]Z",
    )
    .map_err(|e| e.to_string())?;
    let stamp = now.format(&format).map_err(|e| e.to_string())?;
    let file_path = dir.join(format!("run-{stamp}.json"));

    fs::write(&file_path, payload).map_err(|e| e.to_string())?;

    let path_str = file_path.display().to_string();
    tracing_free_log(&format!("[spike] wrote results to {path_str}"));

    // Give the write a moment to flush to disk, then force-close so an
    // unattended run never blocks on a lingering window/process.
    let app_for_exit = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        app_for_exit.exit(0);
        // Safety net in case `exit` doesn't tear down the WebView2 host
        // process fast enough on its own.
        std::thread::sleep(Duration::from_secs(2));
        std::process::exit(0);
    });

    Ok(path_str)
}

fn tracing_free_log(msg: &str) {
    // Deliberately not pulling in tracing/tracing-subscriber for a
    // throwaway spike shell - eprintln is enough to see progress in the
    // terminal that launched `tauri dev`.
    eprintln!("{msg}");
}

/// Forwards a JS-side console.error/window.onerror message to a plain text
/// log file on disk. The built app runs as a `windows_subsystem = "windows"`
/// GUI process in release (and often gets launched detached even in debug),
/// so stdout/stderr and the WebView2 devtools console aren't reliably
/// observable from outside - this is the only way to see JS runtime errors
/// from an unattended run.
#[tauri::command]
fn client_log(level: String, message: String) -> Result<(), String> {
    let dir = results_dir();
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let line = format!("[{level}] {message}\n");
    eprint!("{line}");
    use std::io::Write;
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("client.log"))
        .map_err(|e| e.to_string())?;
    f.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![finalize_run, client_log])
        .setup(|app| {
            eprintln!(
                "[spike] webview-render-spike window ready ({})",
                app.package_info().version
            );
            Ok(())
        })
        .on_page_load(|_window, payload| {
            eprintln!("[spike] page load event: {:?} url={}", payload.event(), payload.url());
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
