//! Manual CPU-overhead measurement for the resources sampler (item 2-1
//! success criterion: collector CPU stays under 1% on an 8-core box at a 1s
//! sampling interval). Not part of the default test run - invoked via
//! `scripts/bench-resources.ps1` / `scripts/bench-resources.sh`, which wrap
//! `cargo test --release -p uplink-collectors --test bench_resources_cpu --
//! --ignored` and measure the child process's own CPU time, since sampling
//! itself only needs `ResourceSampler::sample` - no store/alert/backend
//! plumbing.

use std::time::{Duration, Instant};

use uplink_collectors::resources::common::ResourceSampler;
use uplink_collectors::service::PillarBuildContext;
use uplink_core::collector::PrivilegeMode;
use uplink_proto::resources::ResourceSettings;

const RUN_SECONDS: u64 = 60;
const INTERVAL: Duration = Duration::from_secs(1);

#[cfg(target_os = "windows")]
#[test]
#[ignore = "manual CPU-overhead measurement; run via scripts/bench-resources.ps1"]
fn run_windows_sampler_for_60_seconds() {
    use uplink_collectors::resources::windows::WindowsResourceSampler;

    let ctx = PillarBuildContext::in_memory(PrivilegeMode::Degraded);
    let mut sampler = WindowsResourceSampler::new(&ctx).expect("build sampler");
    run(&mut sampler);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "manual CPU-overhead measurement; run via scripts/bench-resources.sh"]
fn run_linux_sampler_for_60_seconds() {
    use uplink_collectors::resources::linux::LinuxResourceSampler;

    let ctx = PillarBuildContext::in_memory(PrivilegeMode::Degraded);
    let mut sampler = LinuxResourceSampler::new(&ctx).expect("build sampler");
    run(&mut sampler);
}

fn run(sampler: &mut dyn ResourceSampler) {
    let settings = ResourceSettings::default();
    let deadline = Instant::now() + Duration::from_secs(RUN_SECONDS);
    let mut ticks = 0u32;
    while Instant::now() < deadline {
        let tick_start = Instant::now();
        if let Err(err) = sampler.sample(&settings, true) {
            eprintln!("sample error (ignored for CPU measurement): {err}");
        }
        ticks += 1;
        let elapsed = tick_start.elapsed();
        if elapsed < INTERVAL {
            std::thread::sleep(INTERVAL - elapsed);
        }
    }
    println!("bench_resources_cpu: completed {ticks} samples over {RUN_SECONDS}s");
}
