//! Live probes against public resolvers (item 2-6). Ignored by default
//! because they need Internet access:
//!
//! `cargo test -p uplink-collectors --test reachability_live -- --ignored --nocapture`

use uplink_collectors::reachability::common::{
    resolve_target, HopSeries, PingOptions, PingSeries, ProbeLimits, Target, TraceOptions,
};
use uplink_collectors::reachability::service::platform_prober;
use uplink_core::collector::PrivilegeMode;

async fn live(mode: PrivilegeMode, host: &str) -> Result<(PingSeries, Vec<HopSeries>), String> {
    let prober = platform_prober(mode).map_err(|err| err.to_string())?;
    let mut target = Target::new("live", host);
    target.ping_count = 4;
    target.max_hops = 30;
    let resolved = resolve_target(&target)
        .await
        .map_err(|err| err.to_string())?;
    let limits = ProbeLimits::DEFAULT;
    let ping_options =
        PingOptions::for_target(&target, limits).map_err(|err| format!("ping options: {err}"))?;
    let trace_options =
        TraceOptions::for_target(&target, limits).map_err(|err| format!("trace options: {err}"))?;
    let ping = prober
        .ping(&resolved, &ping_options)
        .await
        .map_err(|err| format!("ping: {err}"))?;
    let hops = prober
        .trace(&resolved, &trace_options)
        .await
        .map_err(|err| format!("trace: {err}"))?;
    println!("{mode:?} {host} ping {:?}", ping.rtts_ms);
    for hop in &hops {
        println!(
            "  ttl {:>2} {:<40} {:?}{}",
            hop.ttl,
            hop.address
                .map_or("*".to_string(), |address| address.to_string()),
            hop.rtts_ms,
            if hop.is_destination {
                " (destination)"
            } else {
                ""
            }
        );
    }
    Ok((ping, hops))
}

fn assert_trace_completed(host: &str, ping: &PingSeries, hops: &[HopSeries]) {
    assert!(
        ping.rtts_ms.iter().any(Option::is_some),
        "{host}: no echo reply"
    );
    assert!(
        hops.last().is_some_and(|hop| hop.is_destination),
        "{host}: trace did not reach the destination"
    );
    let transit = hops
        .iter()
        .filter(|hop| !hop.is_destination && hop.address.is_some())
        .count();
    if transit == 0 {
        println!("{host}: every transit hop silent - is a firewall dropping ICMP time-exceeded?");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "live network: degraded ICMP ping + trace to 1.1.1.1"]
async fn degraded_trace_reaches_ipv4_target() {
    let (ping, hops) = live(PrivilegeMode::Degraded, "1.1.1.1").await.unwrap();
    assert_trace_completed("1.1.1.1", &ping, &hops);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "live network: degraded ICMPv6 ping + trace (skips without IPv6 connectivity)"]
async fn degraded_trace_reaches_ipv6_target() {
    let host = "2606:4700:4700::1111";
    match live(PrivilegeMode::Degraded, host).await {
        Ok((ping, hops)) if ping.rtts_ms.iter().any(Option::is_some) => {
            assert_trace_completed(host, &ping, &hops);
        }
        Ok(_) => println!("{host}: no ICMPv6 echo reply - IPv6 unavailable, skipping"),
        Err(err) => println!("{host}: {err} - IPv6 unavailable, skipping"),
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "privileged trippy-core trace; UNVERIFIED on Windows (needs an elevated Administrator/LocalSystem process), Linux needs CAP_NET_RAW"]
async fn privileged_trace_reaches_ipv4_target() {
    let (ping, hops) = live(PrivilegeMode::Privileged, "1.1.1.1").await.unwrap();
    assert_trace_completed("1.1.1.1", &ping, &hops);
}
