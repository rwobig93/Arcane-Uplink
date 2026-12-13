//! Linux PSI (pressure stall information): parses `/proc/pressure/{cpu,memory,io}` and the
//! cgroup v2 `{cpu,memory,io}.pressure` files, which share one format
//! (`some avg10=.. avg60=.. avg300=.. total=..` plus an optional `full ...` line), and
//! [`PsiReader`] picks which of the two the agent can read.

use std::io;
use std::path::{Path, PathBuf};

use uplink_proto::resources::{
    PressureDetail, PressureResource, PressureSource, PressureStats, PressureWindows,
};

/// Shown when the kernel has no PSI at all (before 4.20, or booted with `psi=0`).
const NO_KERNEL_PSI: &str = "This Linux kernel does not report pressure stall information. It \
    needs Linux 4.20 or later with PSI turned on (for example the psi=1 boot option).";

/// `errno` of `EOPNOTSUPP`, which `/proc/pressure/*` reads fail with when PSI is built in but
/// disabled at boot.
const EOPNOTSUPP: i32 = 95;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PressureLine {
    pub avg10: f64,
    pub avg60: f64,
    pub avg300: f64,
    pub total: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PressureFile {
    pub some: Option<PressureLine>,
    /// Absent where the kernel does not report it; system-wide CPU `full` is reported as zero
    /// since Linux 5.13 and is not meaningful, see [`PsiReader`].
    pub full: Option<PressureLine>,
}

/// Parses one pressure file's contents. Malformed/missing numeric
/// fields default to `0` rather than failing the whole line, so a kernel
/// adding new fields never breaks this parser.
pub fn parse_pressure_file(content: &str) -> PressureFile {
    let mut file = PressureFile::default();
    for line in content.lines() {
        let mut fields = line.split_whitespace();
        let Some(kind) = fields.next() else { continue };
        let mut values = PressureLine::default();
        for field in fields {
            let Some((key, value)) = field.split_once('=') else {
                continue;
            };
            match key {
                "avg10" => values.avg10 = value.parse().unwrap_or(0.0),
                "avg60" => values.avg60 = value.parse().unwrap_or(0.0),
                "avg300" => values.avg300 = value.parse().unwrap_or(0.0),
                "total" => values.total = value.parse().unwrap_or(0),
                _ => {}
            }
        }
        match kind {
            "some" => file.some = Some(values),
            "full" => file.full = Some(values),
            _ => {}
        }
    }
    file
}

/// Reads and parses the pressure file at `path`.
fn read_pressure_file(path: &Path) -> io::Result<PressureFile> {
    std::fs::read_to_string(path).map(|content| parse_pressure_file(&content))
}

/// A readable set of the three pressure files.
#[derive(Debug, Clone, PartialEq)]
enum Source {
    /// `<proc>/pressure/{cpu,memory,io}`.
    System(PathBuf),
    /// `<cgroup dir>/{cpu,memory,io}.pressure` of the agent's own cgroup.
    Cgroup(PathBuf),
}

impl Source {
    fn kind(&self) -> PressureSource {
        match self {
            Self::System(_) => PressureSource::LinuxSystem,
            Self::Cgroup(_) => PressureSource::LinuxCgroup,
        }
    }

    fn file(&self, resource: &str) -> PathBuf {
        match self {
            Self::System(dir) => dir.join(resource),
            Self::Cgroup(dir) => dir.join(format!("{resource}.pressure")),
        }
    }

    /// The CPU, memory and I/O files; fails if any of them cannot be read.
    fn read(&self) -> io::Result<[PressureFile; 3]> {
        Ok([
            read_pressure_file(&self.file("cpu"))?,
            read_pressure_file(&self.file("memory"))?,
            read_pressure_file(&self.file("io"))?,
        ])
    }
}

fn resource(file: PressureFile, keep_full: bool) -> PressureResource {
    let windows = |line: PressureLine| PressureWindows {
        avg10: line.avg10,
        avg60: line.avg60,
        avg300: line.avg300,
    };
    let full = file.full.filter(|_| keep_full);
    PressureResource {
        some: file.some.map(windows),
        full: full.map(windows),
        some_total_us: file.some.map(|line| line.total),
        full_total_us: full.map(|line| line.total),
    }
}

/// True for the errors that mean "this kernel has no PSI" rather than "PSI is there but this
/// process cannot read it".
fn is_missing_psi(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::NotFound || err.raw_os_error() == Some(EOPNOTSUPP)
}

/// Reads pressure from the best source the agent can read.
///
/// The source is resolved once at construction: system-wide PSI, else the agent's own cgroup v2
/// directory (containers and kernels that expose only cgroup PSI), else unavailable. It is
/// resolved again only when a read from the current source fails.
pub struct PsiReader {
    proc_root: PathBuf,
    cgroup_root: PathBuf,
    source: Option<Source>,
    unavailable: Option<String>,
}

impl PsiReader {
    pub fn new(proc_root: PathBuf, cgroup_root: PathBuf) -> Self {
        let mut reader = Self {
            proc_root,
            cgroup_root,
            source: None,
            unavailable: None,
        };
        reader.resolve();
        reader
    }

    pub fn is_available(&self) -> bool {
        self.source.is_some()
    }

    /// Why no pressure data is available; `None` while a source is readable.
    pub fn unavailable_reason(&self) -> Option<&str> {
        self.unavailable.as_deref()
    }

    /// One reading, or `None` when no source is readable.
    pub fn read(&mut self) -> Option<PressureStats> {
        let source = self.source.as_ref()?;
        if let Ok(files) = source.read() {
            return Some(Self::stats(source, files));
        }
        self.resolve();
        let source = self.source.as_ref()?;
        source.read().ok().map(|files| Self::stats(source, files))
    }

    fn stats(source: &Source, [cpu, memory, io]: [PressureFile; 3]) -> PressureStats {
        // System-wide CPU `full` is undefined and reported as zero, so it is not passed on.
        let cpu = resource(cpu, !matches!(source, Source::System(_)));
        let memory = resource(memory, true);
        let io = resource(io, true);
        let some_avg10 = |resource: &PressureResource| resource.some.map_or(0.0, |w| w.avg10);
        PressureStats {
            cpu_some_avg10: some_avg10(&cpu),
            memory_some_avg10: some_avg10(&memory),
            io_some_avg10: some_avg10(&io),
            detail: Some(PressureDetail {
                source: source.kind(),
                cpu,
                memory,
                io,
                windows: None,
            }),
        }
    }

    fn resolve(&mut self) {
        let system = Source::System(self.proc_root.join("pressure"));
        let mut errors = Vec::new();
        let mut candidates = vec![system];
        match self.own_cgroup_dir() {
            Ok(dir) => candidates.push(Source::Cgroup(dir)),
            Err(err) => errors.push(err),
        }
        for candidate in candidates {
            match candidate.read() {
                Ok(_) => {
                    self.source = Some(candidate);
                    self.unavailable = None;
                    return;
                }
                Err(err) => errors.push(err),
            }
        }
        self.source = None;
        self.unavailable = Some(errors.iter().find(|err| !is_missing_psi(err)).map_or_else(
            || NO_KERNEL_PSI.to_string(),
            |err| format!("Pressure stall information could not be read: {err}"),
        ));
    }

    /// The agent's cgroup v2 directory from the `0::<path>` line of `/proc/self/cgroup`.
    fn own_cgroup_dir(&self) -> io::Result<PathBuf> {
        let content = std::fs::read_to_string(self.proc_root.join("self/cgroup"))?;
        let path = content
            .lines()
            .find_map(|line| line.strip_prefix("0::"))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no cgroup v2 entry"))?;
        Ok(self.cgroup_root.join(path.trim().trim_start_matches('/')))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    const CPU_FULL: &str = include_str!("../../../tests/fixtures/resources/proc_pressure_cpu_full");
    const CGROUP_CPU: &str = include_str!("../../../tests/fixtures/resources/cgroup_cpu_pressure");
    const MEMORY: &str = include_str!("../../../tests/fixtures/resources/proc_pressure_memory");

    /// A scratch directory removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "uplink-psi-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, relative: &str, content: &str) {
            let path = self.0.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }

        fn proc(&self) -> PathBuf {
            self.0.join("proc")
        }

        fn cgroup(&self) -> PathBuf {
            self.0.join("cgroup")
        }

        fn reader(&self) -> PsiReader {
            PsiReader::new(self.proc(), self.cgroup())
        }

        fn write_system(&self) {
            self.write("proc/pressure/cpu", CPU_FULL);
            self.write("proc/pressure/memory", MEMORY);
            self.write("proc/pressure/io", MEMORY);
        }

        fn write_cgroup(&self) {
            self.write("proc/self/cgroup", "0::/system.slice/uplink.service\n");
            for name in ["cpu", "memory", "io"] {
                self.write(
                    &format!("cgroup/system.slice/uplink.service/{name}.pressure"),
                    CGROUP_CPU,
                );
            }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn parses_cpu_pressure_with_only_some_line() {
        let fixture = include_str!("../../../tests/fixtures/resources/proc_pressure_cpu");
        let file = parse_pressure_file(fixture);
        assert_eq!(
            file.some,
            Some(PressureLine {
                avg10: 1.23,
                avg60: 0.98,
                avg300: 0.50,
                total: 123_456,
            })
        );
        assert_eq!(file.full, None);
    }

    #[test]
    fn parses_memory_pressure_with_some_and_full() {
        let file = parse_pressure_file(MEMORY);
        assert_eq!(
            file.some,
            Some(PressureLine {
                avg10: 2.5,
                avg60: 1.1,
                avg300: 0.75,
                total: 987_654,
            })
        );
        assert_eq!(
            file.full,
            Some(PressureLine {
                avg10: 0.10,
                avg60: 0.05,
                avg300: 0.01,
                total: 4_321,
            })
        );
    }

    #[test]
    fn tolerates_unknown_fields_and_blank_lines() {
        let file =
            parse_pressure_file("some avg10=1.00 avg60=1.00 avg300=1.00 total=1 extra=99\n\n");
        assert_eq!(file.some.unwrap().avg10, 1.0);
    }

    #[test]
    fn empty_content_yields_empty_file() {
        assert_eq!(parse_pressure_file(""), PressureFile::default());
    }

    #[test]
    fn the_system_source_fills_memory_and_io_full_and_drops_cpu_full() {
        let scratch = Scratch::new();
        scratch.write_system();
        let mut reader = scratch.reader();
        assert!(reader.is_available());
        assert_eq!(reader.unavailable_reason(), None);

        let stats = reader.read().expect("pressure");
        assert_eq!(stats.cpu_some_avg10, 1.23);
        assert_eq!(stats.memory_some_avg10, 2.5);
        let detail = stats.detail.expect("detail");
        assert_eq!(detail.source, PressureSource::LinuxSystem);
        assert_eq!(detail.cpu.full, None);
        assert_eq!(detail.cpu.full_total_us, None);
        assert_eq!(detail.cpu.some_total_us, Some(123_456));
        assert_eq!(detail.memory.full.map(|w| w.avg10), Some(0.10));
        assert_eq!(detail.io.full_total_us, Some(4_321));
        assert_eq!(detail.memory.some.map(|w| w.avg300), Some(0.75));
    }

    #[test]
    fn the_cgroup_source_keeps_cpu_full() {
        let scratch = Scratch::new();
        scratch.write_cgroup();
        let mut reader = scratch.reader();

        let detail = reader.read().expect("pressure").detail.expect("detail");
        assert_eq!(detail.source, PressureSource::LinuxCgroup);
        assert_eq!(detail.cpu.full.map(|w| w.avg10), Some(2.25));
        assert_eq!(detail.cpu.full_total_us, Some(55_000));
    }

    #[test]
    fn the_system_source_wins_over_the_cgroup() {
        let scratch = Scratch::new();
        scratch.write_system();
        scratch.write_cgroup();
        let detail = scratch.reader().read().unwrap().detail.unwrap();
        assert_eq!(detail.source, PressureSource::LinuxSystem);
    }

    #[test]
    fn with_neither_source_pressure_is_unavailable_with_the_kernel_reason() {
        let scratch = Scratch::new();
        std::fs::create_dir_all(scratch.proc()).unwrap();
        let mut reader = scratch.reader();
        assert!(!reader.is_available());
        assert_eq!(reader.unavailable_reason(), Some(NO_KERNEL_PSI));
        assert_eq!(reader.read(), None);
    }

    #[test]
    fn a_source_that_stops_being_readable_is_resolved_again() {
        let scratch = Scratch::new();
        scratch.write_system();
        scratch.write_cgroup();
        let mut reader = scratch.reader();
        assert_eq!(
            reader.read().unwrap().detail.unwrap().source,
            PressureSource::LinuxSystem
        );

        std::fs::remove_dir_all(scratch.proc().join("pressure")).unwrap();
        let detail = reader.read().expect("falls back").detail.unwrap();
        assert_eq!(detail.source, PressureSource::LinuxCgroup);

        std::fs::remove_dir_all(scratch.cgroup()).unwrap();
        assert_eq!(reader.read(), None);
        assert!(!reader.is_available());
        assert_eq!(reader.unavailable_reason(), Some(NO_KERNEL_PSI));
    }
}
