//! Disk scan benchmark: throughput, memory and cancel latency of the walker
//! and the NTFS MFT source, printed as JSON for `scripts/perf`.
//!
//! ```text
//! diskscan_bench --generate <dir> [--entries 1000000] [--depth 8] [--fanout 12]
//! diskscan_bench --root <path> [--root <path>...] [--threads N] [--cold]
//!                [--cancel-after-ms N] [--json <out>]
//! diskscan_bench --source mft --volume C [--parity] [--json <out>]
//! ```
//!
//! `--source mft` needs an elevated console. `--cold` only records that the
//! caller dropped the page cache first (Linux); Windows walker runs are
//! warm only.
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use uplink_osops::scan::{no_progress, CancelToken, ScanOptions, ScanOutcome, ScanRoot, Scanner};
#[cfg(windows)]
use uplink_osops::scan::{DirFlags, FileFlags, TreeSnapshot};

#[derive(Debug, Default)]
struct Args {
    generate: Option<PathBuf>,
    entries: u64,
    depth: u32,
    fanout: u32,
    roots: Vec<PathBuf>,
    threads: Option<usize>,
    cold: bool,
    cancel_after_ms: Option<u64>,
    source: String,
    volume: Option<String>,
    parity: bool,
    json: Option<PathBuf>,
}

impl Args {
    fn parse() -> Result<Self, String> {
        let mut args = Args {
            entries: 1_000_000,
            depth: 8,
            fanout: 12,
            source: "walker".into(),
            ..Args::default()
        };
        let mut items = std::env::args().skip(1);
        while let Some(flag) = items.next() {
            let mut value = || items.next().ok_or(format!("{flag} needs a value"));
            match flag.as_str() {
                "--generate" => args.generate = Some(value()?.into()),
                "--entries" => args.entries = value()?.parse().map_err(|_| "bad --entries")?,
                "--depth" => args.depth = value()?.parse().map_err(|_| "bad --depth")?,
                "--fanout" => args.fanout = value()?.parse().map_err(|_| "bad --fanout")?,
                "--root" => args.roots.push(value()?.into()),
                "--threads" => args.threads = Some(value()?.parse().map_err(|_| "bad --threads")?),
                "--cold" => args.cold = true,
                "--cancel-after-ms" => {
                    args.cancel_after_ms =
                        Some(value()?.parse().map_err(|_| "bad --cancel-after-ms")?)
                }
                "--source" => args.source = value()?,
                "--volume" => args.volume = Some(value()?),
                "--parity" => args.parity = true,
                "--json" => args.json = Some(value()?.into()),
                other => return Err(format!("unknown argument {other}")),
            }
        }
        Ok(args)
    }
}

/// Creates `entries` files and folders: folders `fanout` wide down to
/// `depth`, files spread over them with a fixed size mix (mostly small enough to stay resident in the file table,
/// one in 2000 notable). Reuses an existing tree with a marker file.
fn generate(root: &Path, entries: u64, depth: u32, fanout: u32) -> std::io::Result<()> {
    let marker = root.join(".diskscan-tree");
    let expected = format!("{entries} {depth} {fanout}");
    if std::fs::read_to_string(&marker).is_ok_and(|text| text == expected) {
        eprintln!("reusing {}", root.display());
        return Ok(());
    }
    if root.exists() {
        std::fs::remove_dir_all(root)?;
    }
    std::fs::create_dir_all(root)?;
    let dir_budget = (entries / 20).max(1);
    let mut dirs = vec![root.to_path_buf()];
    let mut frontier = vec![(root.to_path_buf(), 0u32)];
    while let Some((dir, level)) = frontier.pop() {
        if level >= depth || dirs.len() as u64 >= dir_budget {
            continue;
        }
        for index in 0..fanout {
            if dirs.len() as u64 >= dir_budget {
                break;
            }
            let child = dir.join(format!("d{level}-{index}"));
            std::fs::create_dir(&child)?;
            dirs.push(child.clone());
            frontier.push((child, level + 1));
        }
    }
    let files = entries.saturating_sub(dirs.len() as u64);
    let small = vec![b'x'; 600];
    let large = vec![b'y'; 1536 * 1024];
    for index in 0..files {
        let dir = &dirs[(index.wrapping_mul(2_654_435_761) % dirs.len() as u64) as usize];
        let ext = ["txt", "dll", "png", "json", "log", "bin"][(index % 6) as usize];
        let body: &[u8] = if index % 2000 == 0 {
            &large
        } else {
            &small[..(index % 600) as usize]
        };
        std::fs::write(dir.join(format!("f{index}.{ext}")), body)?;
        if index % 100_000 == 0 {
            eprintln!("generated {index} of {files} files");
        }
    }
    std::fs::write(marker, expected)
}

fn peak_rss_bytes() -> u64 {
    #[cfg(windows)]
    {
        use windows::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;
        let mut counters = PROCESS_MEMORY_COUNTERS::default();
        // SAFETY: the counters struct is passed with its size.
        let ok = unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut counters,
                std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            )
        };
        if ok.is_ok() {
            counters.PeakWorkingSetSize as u64
        } else {
            0
        }
    }
    #[cfg(not(windows))]
    {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|text| {
                text.lines()
                    .find_map(|line| line.strip_prefix("VmHWM:"))
                    .and_then(|rest| {
                        rest.trim()
                            .trim_end_matches("kB")
                            .trim()
                            .parse::<u64>()
                            .ok()
                    })
            })
            .map_or(0, |kb| kb * 1024)
    }
}

fn fs_type(path: &Path) -> String {
    let volumes = uplink_osops::volumes::Volumes::shared().list(Duration::from_secs(2));
    let absolute = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = absolute.to_string_lossy().to_lowercase();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text).to_string();
    volumes
        .volumes
        .iter()
        .flat_map(|volume| volume.mount_paths.iter().map(move |mount| (mount, volume)))
        .filter(|(mount, _)| text.starts_with(&mount.to_lowercase()))
        .max_by_key(|(mount, _)| mount.len())
        .map(|(_, volume)| volume.fs_type.clone())
        .unwrap_or_default()
}

fn json_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into())
}

fn walker_outcome(args: &Args) -> Result<(ScanOutcome, f64, Option<f64>), String> {
    let roots = args
        .roots
        .iter()
        .map(|root| ScanRoot::new(root, "bench"))
        .collect();
    let options = ScanOptions {
        threads: args.threads,
        background_priority: false,
        ..ScanOptions::for_roots(roots)
    };
    let cancel_latency = match args.cancel_after_ms {
        Some(after) => {
            let cancel = CancelToken::new();
            let trigger = cancel.clone();
            let cancelled_at = std::sync::Arc::new(std::sync::Mutex::new(None::<Instant>));
            let stamp = std::sync::Arc::clone(&cancelled_at);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(after));
                *stamp.lock().unwrap() = Some(Instant::now());
                trigger.cancel();
            });
            let result = Scanner::scan(options.clone(), cancel, no_progress());
            let returned = Instant::now();
            let latency = cancelled_at
                .lock()
                .unwrap()
                .map(|at| returned.duration_since(at).as_secs_f64() * 1000.0);
            if result.is_ok() {
                eprintln!("the scan finished before the cancel; raise the tree size");
            }
            latency
        }
        None => None,
    };
    let started = Instant::now();
    let outcome = Scanner::scan(options, CancelToken::new(), no_progress())
        .map_err(|error| error.to_string())?;
    Ok((outcome, started.elapsed().as_secs_f64(), cancel_latency))
}

/// Folder differences between the two sources other than the documented
/// ones: hard-link placement, cloud folders, pseudo-folders and folders
/// the walker could not read.
#[cfg(windows)]
fn parity_differences(mft: &TreeSnapshot, walker: &TreeSnapshot) -> Vec<String> {
    let excluded = |path: &str, snapshot: &TreeSnapshot| {
        snapshot.dirs.iter().any(|(other, dir)| {
            path.starts_with(other.as_str())
                && dir.flags
                    & (DirFlags::UNREADABLE
                        | DirFlags::CLOUD_SKIPPED
                        | DirFlags::SYSTEM_METADATA
                        | DirFlags::UNPLACED
                        | DirFlags::PARTIAL
                        | DirFlags::ERROR)
                        .bits()
                    != 0
        })
    };
    let hardlinked: Vec<&str> = mft
        .files
        .iter()
        .chain(&walker.files)
        .filter(|file| file.flags & FileFlags::HARDLINKED.bits() != 0)
        .map(|file| file.path.as_str())
        .collect();
    let mut out = Vec::new();
    for (path, dir) in &walker.dirs {
        if excluded(path, walker) || excluded(path, mft) {
            continue;
        }
        if hardlinked
            .iter()
            .any(|file| file.starts_with(path.as_str()))
        {
            continue;
        }
        match mft.dirs.get(path) {
            Some(other)
                if other.alloc == dir.alloc
                    && other.logical == dir.logical
                    && other.files == dir.files => {}
            other => out.push(format!(
                "{path}: walker {}/{}/{} mft {:?}",
                dir.alloc,
                dir.logical,
                dir.files,
                other.map(|o| (o.alloc, o.logical, o.files))
            )),
        }
    }
    out
}

#[cfg(windows)]
fn mft_run(args: &Args) -> Result<String, String> {
    use uplink_osops::scan::ntfs::MftScan;
    let letter = args
        .volume
        .clone()
        .ok_or("--source mft needs --volume <letter>")?;
    let letter = letter.trim_end_matches([':', '\\']).to_uppercase();
    let list = uplink_osops::volumes::Volumes::shared().list(Duration::from_secs(2));
    let volume = list
        .volumes
        .iter()
        .find(|volume| {
            volume
                .mount_paths
                .iter()
                .any(|path| path.to_uppercase().starts_with(&format!("{letter}:")))
        })
        .ok_or(format!("no volume {letter}:"))?
        .clone();

    // Reader-only pass for the reader's peak memory.
    let before = peak_rss_bytes();
    let read_started = Instant::now();
    let mut records = 0u64;
    let stream = MftScan::facts(&volume, CancelToken::new(), no_progress())
        .map_err(|error| error.reason())?;
    for batch in stream {
        let batch = batch.map_err(|error| error.reason())?;
        records += u64::from(batch.records_read);
    }
    let read_secs = read_started.elapsed().as_secs_f64();
    let reader_peak = peak_rss_bytes().saturating_sub(before);

    let started = Instant::now();
    let options = ScanOptions::default();
    let outcome = MftScan::run(&volume, &options, CancelToken::new(), no_progress())
        .map_err(|error| error.reason())?;
    let elapsed = started.elapsed().as_secs_f64();
    let stats = outcome.report.mft.unwrap_or_default();
    let totals = outcome.tree.totals();

    let parity = if args.parity {
        let root = volume.primary_path().unwrap_or("C:\\").to_string();
        let walker = Scanner::scan(
            ScanOptions::for_roots(vec![ScanRoot::new(&root, &volume.id.0)]),
            CancelToken::new(),
            no_progress(),
        )
        .map_err(|error| error.to_string())?;
        let differences = parity_differences(&outcome.tree.snapshot(), &walker.tree.snapshot());
        for line in differences.iter().take(50) {
            eprintln!("parity: {line}");
        }
        format!(
            ",\"parity_differences\":{},\"walker_elapsed_ms\":{:.0}",
            differences.len(),
            walker.report.elapsed.as_secs_f64() * 1000.0
        )
    } else {
        String::new()
    };

    Ok(format!(
        concat!(
            "{{\"source\":\"mft\",\"entries\":{},\"dirs\":{},\"notable_files\":{},",
            "\"elapsed_ms\":{:.0},\"entries_per_sec\":{:.0},\"records_per_sec\":{:.0},",
            "\"read_elapsed_ms\":{:.0},\"retained_bytes\":{},\"peak_rss_bytes\":{},",
            "\"reader_peak_bytes\":{},\"corrupt\":{},\"torn\":{},\"unreadable\":0,",
            "\"cancel_latency_ms\":null,\"threads\":null,\"cold\":false,",
            "\"os\":{},\"fs_type\":\"NTFS\"{}}}"
        ),
        totals.files + totals.dirs,
        totals.dirs,
        outcome.tree.file_count(),
        elapsed * 1000.0,
        (totals.files + totals.dirs) as f64 / elapsed.max(1e-6),
        records as f64 / read_secs.max(1e-6),
        read_secs * 1000.0,
        outcome.tree.memory_bytes(),
        peak_rss_bytes(),
        reader_peak,
        stats.corrupt,
        stats.torn,
        json_string(std::env::consts::OS),
        parity
    ))
}

#[cfg(not(windows))]
fn mft_run(_args: &Args) -> Result<String, String> {
    Err("the MFT source is only available on Windows".into())
}

fn run() -> Result<String, String> {
    let args = Args::parse()?;
    let json = measure(&args)?;
    if let Some(out) = &args.json {
        std::fs::write(out, &json)
            .map_err(|e| format!("could not write {}: {e}", out.display()))?;
    }
    Ok(json)
}

fn measure(args: &Args) -> Result<String, String> {
    if let Some(dir) = &args.generate {
        generate(dir, args.entries, args.depth, args.fanout).map_err(|e| e.to_string())?;
        return Ok(format!(
            "{{\"generated\":{}}}",
            json_string(&dir.display().to_string())
        ));
    }
    if args.source == "mft" {
        return mft_run(args);
    }
    if args.roots.is_empty() {
        return Err(
            "give --root <path>, --generate <dir> or --source mft --volume <letter>".into(),
        );
    }
    let (outcome, elapsed, cancel_latency) = walker_outcome(args)?;
    let totals = outcome.tree.totals();
    let threads = args.threads.unwrap_or_else(|| {
        std::thread::available_parallelism()
            .map_or(4, |n| n.get())
            .min(8)
    });
    Ok(format!(
        concat!(
            "{{\"source\":\"walker\",\"entries\":{},\"dirs\":{},\"notable_files\":{},",
            "\"elapsed_ms\":{:.0},\"entries_per_sec\":{:.0},\"retained_bytes\":{},",
            "\"peak_rss_bytes\":{},\"cancel_latency_ms\":{},\"unreadable\":{},",
            "\"threads\":{},\"cold\":{},\"os\":{},\"fs_type\":{}}}"
        ),
        totals.files + totals.dirs,
        totals.dirs,
        outcome.tree.file_count(),
        elapsed * 1000.0,
        (totals.files + totals.dirs) as f64 / elapsed.max(1e-6),
        outcome.tree.memory_bytes(),
        peak_rss_bytes(),
        cancel_latency.map_or("null".to_string(), |ms| format!("{ms:.1}")),
        outcome.report.unreadable,
        threads,
        args.cold,
        json_string(std::env::consts::OS),
        json_string(&fs_type(&args.roots[0]))
    ))
}

fn main() {
    match run() {
        Ok(json) => println!("{json}"),
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    }
}
