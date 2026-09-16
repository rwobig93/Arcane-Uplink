//! CPU overhead measurement for the collecting process itself (spike step 6),
//! via `GetProcessTimes` deltas normalized by wall-clock time and CPU count.

use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

pub struct CpuSample {
    kernel_100ns: u64,
    user_100ns: u64,
    wall: std::time::Instant,
}

fn ft_to_u64(f: FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

pub fn sample() -> CpuSample {
    unsafe {
        let h = GetCurrentProcess();
        let (mut creation, mut exit, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        let _ = GetProcessTimes(h, &mut creation, &mut exit, &mut kernel, &mut user);
        CpuSample {
            kernel_100ns: ft_to_u64(kernel),
            user_100ns: ft_to_u64(user),
            wall: std::time::Instant::now(),
        }
    }
}

/// CPU usage percent (0-100, normalized across all logical CPUs) between two
/// samples.
pub fn cpu_percent(start: &CpuSample, end: &CpuSample) -> f64 {
    let num_cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1) as f64;
    let cpu_100ns = (end.kernel_100ns.saturating_sub(start.kernel_100ns))
        + (end.user_100ns.saturating_sub(start.user_100ns));
    let wall_100ns = end.wall.duration_since(start.wall).as_nanos() as f64 / 100.0;
    if wall_100ns <= 0.0 {
        return 0.0;
    }
    (cpu_100ns as f64 / wall_100ns) * 100.0 / num_cpus
}
