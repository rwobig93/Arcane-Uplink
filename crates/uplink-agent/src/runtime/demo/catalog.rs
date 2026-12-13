//! The fictional machine the demo agent describes: apps, remote endpoints
//! and installed packages. Names are invented; addresses come from the
//! documentation ranges (RFC 5737, RFC 3849) and the autonomous system
//! numbers from the documentation range (RFC 5398).

use uplink_proto::network::AppRef;

use super::signal::Signal;

const MB: f64 = 1_048_576.0;

/// One running application, as a process and as a network and software
/// identity.
pub struct DemoApp {
    pub id: &'static str,
    pub process: &'static str,
    pub exe_path: &'static str,
    pub services: &'static [&'static str],
    pub system: bool,
    pub pid: u32,
    pub ppid: u32,
    pub cpu: Signal,
    pub memory_mb: Signal,
    pub read_bps: Signal,
    pub write_bps: Signal,
    pub gpu: Option<Signal>,
}

impl DemoApp {
    pub fn app_ref(&self) -> AppRef {
        AppRef {
            app_identity_id: self.id.to_owned(),
            display_name: self.process.to_owned(),
            exe_path: Some(self.exe_path.to_owned()),
            pid: Some(self.pid),
            services: self.services.iter().map(|s| (*s).to_owned()).collect(),
            systemd_unit: None,
            system_process: self.system,
        }
    }

    pub fn memory_bytes(&self, ts_unix_ms: i64) -> u64 {
        (self.memory_mb.at(ts_unix_ms) * MB) as u64
    }

    /// The `services` value of a process row.
    pub fn service_label(&self) -> Option<String> {
        (!self.services.is_empty()).then(|| self.services.join(", "))
    }
}

macro_rules! app {
    ($id:literal, $proc:literal, $title:literal, $exe:literal, $services:expr, $system:literal,
     $pid:literal, $ppid:literal, cpu($cb:literal, $ca:literal), mem($mb:literal, $ma:literal),
     io($rb:literal, $wb:literal), gpu($gpu:expr), seed $seed:literal) => {
        DemoApp {
            id: $id,
            process: $proc,
            exe_path: $exe,
            services: $services,
            system: $system,
            pid: $pid,
            ppid: $ppid,
            cpu: Signal::new($seed, $cb, $ca, 83.0),
            memory_mb: Signal::new($seed + 1, $mb, $ma, 611.0),
            read_bps: Signal::new($seed + 2, $rb, $rb * 0.6, 47.0),
            write_bps: Signal::new($seed + 3, $wb, $wb * 0.6, 59.0),
            gpu: $gpu,
        }
    };
}

pub static APPS: [DemoApp; 12] = [
    app!(
        "exe:contoso-browser",
        "contoso-browser.exe",
        "Contoso Browser",
        r"C:\Program Files\Contoso\Browser\contoso-browser.exe",
        &[],
        false,
        6120,
        1480,
        cpu(9.0, 6.0),
        mem(1_420.0, 120.0),
        io(250_000.0, 90_000.0),
        gpu(Some(Signal::new(61, 14.0, 9.0, 71.0))),
        seed 10
    ),
    app!(
        "exe:woodgrove-build",
        "woodgrove-build.exe",
        "Woodgrove Build Agent",
        r"C:\Program Files\Woodgrove\Build\woodgrove-build.exe",
        &[],
        false,
        7344,
        1480,
        cpu(13.0, 10.0),
        mem(940.0, 160.0),
        io(4_200_000.0, 1_800_000.0),
        gpu(None),
        seed 20
    ),
    app!(
        "exe:northwind-editor",
        "northwind-editor.exe",
        "Northwind Editor",
        r"C:\Program Files\Northwind\Editor\northwind-editor.exe",
        &[],
        false,
        5208,
        1480,
        cpu(4.0, 3.0),
        mem(620.0, 40.0),
        io(120_000.0, 60_000.0),
        gpu(Some(Signal::new(62, 3.0, 2.0, 53.0))),
        seed 30
    ),
    app!(
        "exe:proseware-db",
        "proseware-db.exe",
        "Proseware Database",
        r"C:\Program Files\Proseware\Database\proseware-db.exe",
        &["ProsewareDb"],
        false,
        3300,
        1012,
        cpu(5.0, 3.0),
        mem(2_100.0, 80.0),
        io(2_600_000.0, 3_100_000.0),
        gpu(None),
        seed 40
    ),
    app!(
        "exe:tailspin-sync",
        "tailspin-sync.exe",
        "Tailspin Sync",
        r"C:\Program Files\Tailspin\Sync\tailspin-sync.exe",
        &["TailspinSync"],
        false,
        3412,
        1012,
        cpu(3.0, 2.5),
        mem(210.0, 30.0),
        io(900_000.0, 1_400_000.0),
        gpu(None),
        seed 50
    ),
    app!(
        "exe:litware-chat",
        "litware-chat.exe",
        "Litware Chat",
        r"C:\Program Files\Litware\Chat\litware-chat.exe",
        &[],
        false,
        6804,
        1480,
        cpu(2.0, 1.5),
        mem(380.0, 25.0),
        io(60_000.0, 40_000.0),
        gpu(None),
        seed 60
    ),
    app!(
        "exe:fabrikam-mail",
        "fabrikam-mail.exe",
        "Fabrikam Mail",
        r"C:\Program Files\Fabrikam\Mail\fabrikam-mail.exe",
        &[],
        false,
        6990,
        1480,
        cpu(1.5, 1.0),
        mem(410.0, 20.0),
        io(80_000.0, 50_000.0),
        gpu(None),
        seed 70
    ),
    app!(
        "exe:adatum-player",
        "adatum-player.exe",
        "Adatum Media Player",
        r"C:\Program Files\Adatum\Player\adatum-player.exe",
        &[],
        false,
        7420,
        1480,
        cpu(2.5, 2.0),
        mem(330.0, 30.0),
        io(500_000.0, 20_000.0),
        gpu(Some(Signal::new(63, 11.0, 6.0, 67.0))),
        seed 80
    ),
    app!(
        "exe:wingtip-backup",
        "wingtip-backup.exe",
        "Wingtip Backup",
        r"C:\Program Files\Wingtip\Backup\wingtip-backup.exe",
        &["WingtipBackup"],
        false,
        3588,
        1012,
        cpu(1.0, 0.8),
        mem(140.0, 12.0),
        io(1_800_000.0, 300_000.0),
        gpu(None),
        seed 90
    ),
    app!(
        "exe:svchost",
        "svchost.exe",
        "Service Host",
        r"C:\Windows\System32\svchost.exe",
        &["DnsCache", "Dhcp", "LanmanWorkstation"],
        true,
        1012,
        624,
        cpu(0.8, 0.6),
        mem(95.0, 8.0),
        io(30_000.0, 20_000.0),
        gpu(None),
        seed 100
    ),
    app!(
        "exe:dwm",
        "dwm.exe",
        "Desktop Window Manager",
        r"C:\Windows\System32\dwm.exe",
        &[],
        true,
        1760,
        624,
        cpu(1.2, 0.8),
        mem(180.0, 10.0),
        io(1_000.0, 1_000.0),
        gpu(Some(Signal::new(64, 6.0, 3.0, 61.0))),
        seed 110
    ),
    app!(
        "exe:system",
        "System",
        "System",
        "",
        &[],
        true,
        4,
        0,
        cpu(0.4, 0.3),
        mem(24.0, 2.0),
        io(10_000.0, 10_000.0),
        gpu(None),
        seed 120
    ),
];

/// A remote endpoint on a documentation address with an invented host and a
/// real-world city for the map.
pub struct DemoRemote {
    pub ip: &'static str,
    pub host: &'static str,
    pub city: &'static str,
    pub country: &'static str,
    pub lat: f64,
    pub lon: f64,
    pub asn: u32,
    pub org: &'static str,
}

pub static REMOTES: [DemoRemote; 12] = [
    DemoRemote {
        ip: "192.0.2.10",
        host: "cdn.contoso.example.test",
        city: "Amsterdam",
        country: "NL",
        lat: 52.3676,
        lon: 4.9041,
        asn: 64496,
        org: "Example Transit One",
    },
    DemoRemote {
        ip: "192.0.2.44",
        host: "mail.fabrikam.example.test",
        city: "Frankfurt",
        country: "DE",
        lat: 50.1109,
        lon: 8.6821,
        asn: 64497,
        org: "Example Networks Two",
    },
    DemoRemote {
        ip: "198.51.100.7",
        host: "sync.tailspin.example.test",
        city: "Dublin",
        country: "IE",
        lat: 53.3498,
        lon: -6.2603,
        asn: 64498,
        org: "Example Cloud Three",
    },
    DemoRemote {
        ip: "198.51.100.23",
        host: "chat.litware.example.test",
        city: "Stockholm",
        country: "SE",
        lat: 59.3293,
        lon: 18.0686,
        asn: 64499,
        org: "Example Carrier Four",
    },
    DemoRemote {
        ip: "198.51.100.90",
        host: "stream.adatum.example.test",
        city: "London",
        country: "GB",
        lat: 51.5072,
        lon: -0.1276,
        asn: 64500,
        org: "Example Media Five",
    },
    DemoRemote {
        ip: "203.0.113.5",
        host: "vault.wingtip.example.test",
        city: "Ashburn",
        country: "US",
        lat: 39.0438,
        lon: -77.4874,
        asn: 64501,
        org: "Example Storage Six",
    },
    DemoRemote {
        ip: "203.0.113.60",
        host: "cache.woodgrove.example.test",
        city: "Portland",
        country: "US",
        lat: 45.5152,
        lon: -122.6784,
        asn: 64502,
        org: "Example Hosting Seven",
    },
    DemoRemote {
        ip: "203.0.113.131",
        host: "updates.northwind.example.test",
        city: "Tokyo",
        country: "JP",
        lat: 35.6762,
        lon: 139.6503,
        asn: 64503,
        org: "Example Pacific Eight",
    },
    DemoRemote {
        ip: "192.0.2.201",
        host: "telemetry.example.test",
        city: "Sydney",
        country: "AU",
        lat: -33.8688,
        lon: 151.2093,
        asn: 64504,
        org: "Example Oceania Nine",
    },
    DemoRemote {
        ip: "198.51.100.150",
        host: "api.proseware.example.test",
        city: "Sao Paulo",
        country: "BR",
        lat: -23.5505,
        lon: -46.6333,
        asn: 64505,
        org: "Example Latam Ten",
    },
    DemoRemote {
        ip: "203.0.113.200",
        host: "edge.contoso.example.test",
        city: "Mumbai",
        country: "IN",
        lat: 19.0760,
        lon: 72.8777,
        asn: 64506,
        org: "Example Subcontinent Eleven",
    },
    DemoRemote {
        ip: "2001:db8::53",
        host: "dns6.example.test",
        city: "Singapore",
        country: "SG",
        lat: 1.3521,
        lon: 103.8198,
        asn: 64507,
        org: "Example Asia Twelve",
    },
];

/// One long-lived connection between an app and a remote endpoint.
pub struct DemoFlow {
    pub app: usize,
    pub remote: usize,
    pub udp: bool,
    pub inbound: bool,
    pub port: u16,
    /// Typical download rate in bytes per second.
    pub rx_bps: f64,
    /// Typical upload rate in bytes per second.
    pub tx_bps: f64,
    pub connections: u64,
    /// How long ago the flow was first seen.
    pub first_seen_hours_ago: i64,
}

pub static FLOWS: [DemoFlow; 14] = [
    DemoFlow {
        app: 0,
        remote: 0,
        udp: false,
        inbound: false,
        port: 443,
        rx_bps: 780_000.0,
        tx_bps: 60_000.0,
        connections: 14,
        first_seen_hours_ago: 700,
    },
    DemoFlow {
        app: 0,
        remote: 10,
        udp: true,
        inbound: false,
        port: 443,
        rx_bps: 210_000.0,
        tx_bps: 30_000.0,
        connections: 3,
        first_seen_hours_ago: 500,
    },
    DemoFlow {
        app: 1,
        remote: 6,
        udp: false,
        inbound: false,
        port: 443,
        rx_bps: 2_400_000.0,
        tx_bps: 300_000.0,
        connections: 8,
        first_seen_hours_ago: 300,
    },
    DemoFlow {
        app: 2,
        remote: 7,
        udp: false,
        inbound: false,
        port: 443,
        rx_bps: 40_000.0,
        tx_bps: 4_000.0,
        connections: 2,
        first_seen_hours_ago: 120,
    },
    DemoFlow {
        app: 3,
        remote: 9,
        udp: false,
        inbound: true,
        port: 5432,
        rx_bps: 150_000.0,
        tx_bps: 520_000.0,
        connections: 5,
        first_seen_hours_ago: 900,
    },
    DemoFlow {
        app: 4,
        remote: 2,
        udp: false,
        inbound: false,
        port: 443,
        rx_bps: 90_000.0,
        tx_bps: 1_300_000.0,
        connections: 4,
        first_seen_hours_ago: 800,
    },
    DemoFlow {
        app: 5,
        remote: 3,
        udp: false,
        inbound: false,
        port: 443,
        rx_bps: 35_000.0,
        tx_bps: 18_000.0,
        connections: 2,
        first_seen_hours_ago: 600,
    },
    DemoFlow {
        app: 5,
        remote: 3,
        udp: true,
        inbound: false,
        port: 3478,
        rx_bps: 12_000.0,
        tx_bps: 12_000.0,
        connections: 1,
        first_seen_hours_ago: 600,
    },
    DemoFlow {
        app: 6,
        remote: 1,
        udp: false,
        inbound: false,
        port: 993,
        rx_bps: 22_000.0,
        tx_bps: 6_000.0,
        connections: 3,
        first_seen_hours_ago: 1_000,
    },
    DemoFlow {
        app: 7,
        remote: 4,
        udp: false,
        inbound: false,
        port: 443,
        rx_bps: 3_800_000.0,
        tx_bps: 40_000.0,
        connections: 2,
        first_seen_hours_ago: 48,
    },
    DemoFlow {
        app: 8,
        remote: 5,
        udp: false,
        inbound: false,
        port: 443,
        rx_bps: 25_000.0,
        tx_bps: 1_700_000.0,
        connections: 2,
        first_seen_hours_ago: 36,
    },
    DemoFlow {
        app: 9,
        remote: 11,
        udp: true,
        inbound: false,
        port: 53,
        rx_bps: 3_000.0,
        tx_bps: 1_000.0,
        connections: 40,
        first_seen_hours_ago: 1_200,
    },
    DemoFlow {
        app: 9,
        remote: 8,
        udp: false,
        inbound: false,
        port: 443,
        rx_bps: 5_000.0,
        tx_bps: 2_000.0,
        connections: 6,
        first_seen_hours_ago: 1_100,
    },
    DemoFlow {
        app: 1,
        remote: 7,
        udp: false,
        inbound: false,
        port: 80,
        rx_bps: 90_000.0,
        tx_bps: 9_000.0,
        connections: 2,
        first_seen_hours_ago: 6,
    },
];

/// A package in the software inventory. `previous` marks an update seen in
/// the install history.
pub struct DemoPackage {
    pub name: &'static str,
    pub version: &'static str,
    pub previous: Option<&'static str>,
    pub publisher: &'static str,
    pub source: &'static str,
    pub folder: &'static str,
    pub size_mb: u64,
    pub installed_days_ago: i64,
    /// Hours since the last update, when the package was updated.
    pub updated_hours_ago: Option<i64>,
    /// Index into [`APPS`] for packages that run as a process.
    pub app: Option<usize>,
}

pub static PACKAGES: [DemoPackage; 18] = [
    DemoPackage {
        name: "Contoso Browser",
        version: "128.0.2",
        previous: Some("127.0.1"),
        publisher: "Contoso Ltd",
        source: "winget",
        folder: r"C:\Program Files\Contoso\Browser",
        size_mb: 612,
        installed_days_ago: 400,
        updated_hours_ago: Some(52),
        app: Some(0),
    },
    DemoPackage {
        name: "Woodgrove Build Agent",
        version: "7.4.0",
        previous: None,
        publisher: "Woodgrove Bank",
        source: "msi",
        folder: r"C:\Program Files\Woodgrove\Build",
        size_mb: 940,
        installed_days_ago: 21,
        updated_hours_ago: None,
        app: Some(1),
    },
    DemoPackage {
        name: "Northwind Editor",
        version: "4.9.1",
        previous: Some("4.8.3"),
        publisher: "Northwind Traders",
        source: "winget",
        folder: r"C:\Program Files\Northwind\Editor",
        size_mb: 310,
        installed_days_ago: 260,
        updated_hours_ago: Some(118),
        app: Some(2),
    },
    DemoPackage {
        name: "Proseware Database",
        version: "15.2",
        previous: None,
        publisher: "Proseware, Inc.",
        source: "registry",
        folder: r"C:\Program Files\Proseware\Database",
        size_mb: 2_850,
        installed_days_ago: 380,
        updated_hours_ago: None,
        app: Some(3),
    },
    DemoPackage {
        name: "Tailspin Sync",
        version: "3.1.4",
        previous: None,
        publisher: "Tailspin Toys",
        source: "msix",
        folder: r"C:\Program Files\WindowsApps\TailspinToys.Sync_3.1.4.0_x64__8wekyb3d8bbwe",
        size_mb: 96,
        installed_days_ago: 150,
        updated_hours_ago: None,
        app: Some(4),
    },
    DemoPackage {
        name: "Litware Chat",
        version: "2.31.0",
        previous: Some("2.30.2"),
        publisher: "Litware, Inc.",
        source: "registry",
        folder: r"C:\Program Files\Litware\Chat",
        size_mb: 280,
        installed_days_ago: 310,
        updated_hours_ago: Some(30),
        app: Some(5),
    },
    DemoPackage {
        name: "Fabrikam Mail",
        version: "11.0.6",
        previous: None,
        publisher: "Fabrikam, Inc.",
        source: "registry",
        folder: r"C:\Program Files\Fabrikam\Mail",
        size_mb: 450,
        installed_days_ago: 500,
        updated_hours_ago: None,
        app: Some(6),
    },
    DemoPackage {
        name: "Adatum Media Player",
        version: "9.2.0",
        previous: None,
        publisher: "Adatum Corporation",
        source: "winget",
        folder: r"C:\Program Files\Adatum\Player",
        size_mb: 180,
        installed_days_ago: 12,
        updated_hours_ago: None,
        app: Some(7),
    },
    DemoPackage {
        name: "Wingtip Backup",
        version: "5.0.1",
        previous: None,
        publisher: "Wingtip Toys",
        source: "msi",
        folder: r"C:\Program Files\Wingtip\Backup",
        size_mb: 120,
        installed_days_ago: 9,
        updated_hours_ago: None,
        app: Some(8),
    },
    DemoPackage {
        name: "Fabrikam Runtime 14.40 (x64)",
        version: "14.40.33810",
        previous: Some("14.38.33135"),
        publisher: "Fabrikam, Inc.",
        source: "registry",
        folder: r"C:\Program Files (x86)\Fabrikam\Runtime",
        size_mb: 24,
        installed_days_ago: 700,
        updated_hours_ago: Some(200),
        app: None,
    },
    DemoPackage {
        name: "Contoso Graphics Driver",
        version: "552.12",
        previous: None,
        publisher: "Contoso Ltd",
        source: "registry",
        folder: r"C:\Program Files\Contoso\Graphics",
        size_mb: 1_100,
        installed_days_ago: 40,
        updated_hours_ago: None,
        app: None,
    },
    DemoPackage {
        name: "Northwind Command Line Tools",
        version: "2.8.0",
        previous: None,
        publisher: "Northwind Traders",
        source: "chocolatey",
        folder: r"C:\ProgramData\chocolatey\lib\northwind-cli",
        size_mb: 42,
        installed_days_ago: 90,
        updated_hours_ago: None,
        app: None,
    },
    DemoPackage {
        name: "Tailspin PDF Viewer",
        version: "1.14.0",
        previous: None,
        publisher: "Tailspin Toys",
        source: "winget",
        folder: r"C:\Program Files\Tailspin\Pdf",
        size_mb: 88,
        installed_days_ago: 200,
        updated_hours_ago: None,
        app: None,
    },
    DemoPackage {
        name: "Litware Screen Recorder",
        version: "3.3.2",
        previous: None,
        publisher: "Litware, Inc.",
        source: "scoop",
        folder: r"C:\Users\demo\scoop\apps\litware-recorder",
        size_mb: 150,
        installed_days_ago: 60,
        updated_hours_ago: None,
        app: None,
    },
    DemoPackage {
        name: "Proseware Database Connector",
        version: "15.2.1",
        previous: None,
        publisher: "Proseware, Inc.",
        source: "msi",
        folder: r"C:\Program Files\Proseware\Connector",
        size_mb: 36,
        installed_days_ago: 30,
        updated_hours_ago: None,
        app: None,
    },
    DemoPackage {
        name: "Woodgrove Certificate Helper",
        version: "1.2.0",
        previous: None,
        publisher: "Woodgrove Bank",
        source: "registry",
        folder: r"C:\Program Files\Woodgrove\Certs",
        size_mb: 8,
        installed_days_ago: 330,
        updated_hours_ago: None,
        app: None,
    },
    DemoPackage {
        name: "Adatum Codec Pack",
        version: "4.0.0",
        previous: None,
        publisher: "Adatum Corporation",
        source: "registry",
        folder: r"C:\Program Files\Adatum\Codecs",
        size_mb: 65,
        installed_days_ago: 240,
        updated_hours_ago: None,
        app: None,
    },
    DemoPackage {
        name: "Wingtip Restore Console",
        version: "5.0.0",
        previous: None,
        publisher: "Wingtip Toys",
        source: "msi",
        folder: r"C:\Program Files\Wingtip\Restore",
        size_mb: 54,
        installed_days_ago: 9,
        updated_hours_ago: None,
        app: None,
    },
];

/// Hardware the host-change inventory lists.
pub struct DemoDevice {
    pub id: &'static str,
    pub class: &'static str,
    pub name: &'static str,
    pub details: &'static str,
}

pub static DEVICES: [DemoDevice; 6] = [
    DemoDevice {
        id: "gpu:demo-0",
        class: "gpu",
        name: "Contoso Graphics 4070",
        details: "12 GB",
    },
    DemoDevice {
        id: "disk:demo-0",
        class: "disk",
        name: "Fabrikam NVMe 1 TB",
        details: "System",
    },
    DemoDevice {
        id: "nic:demo-0",
        class: "nic",
        name: "Ethernet",
        details: "2.5 Gbps",
    },
    DemoDevice {
        id: "monitor:demo-0",
        class: "monitor",
        name: "Adatum 27 inch",
        details: "2560x1440",
    },
    DemoDevice {
        id: "usb:demo-keyboard",
        class: "usb",
        name: "Keyboard",
        details: "Northwind",
    },
    DemoDevice {
        id: "usb:demo-headset",
        class: "usb",
        name: "Headset",
        details: "Litware",
    },
];

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::*;

    fn documentation(ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(v4) => {
                let [a, b, c, _] = v4.octets();
                matches!((a, b, c), (192, 0, 2) | (198, 51, 100) | (203, 0, 113))
            }
            IpAddr::V6(v6) => v6.segments()[..2] == [0x2001, 0x0db8],
        }
    }

    #[test]
    fn every_remote_is_a_documentation_address_on_an_invented_host() {
        for remote in &REMOTES {
            let ip: IpAddr = remote.ip.parse().unwrap();
            assert!(documentation(ip), "{} is a routable address", remote.ip);
            assert!(
                remote.host.ends_with(".test"),
                "{} is not reserved",
                remote.host
            );
            assert!((64496..=64511).contains(&remote.asn));
        }
    }

    #[test]
    fn indices_point_at_catalog_entries() {
        for flow in &FLOWS {
            assert!(flow.app < APPS.len() && flow.remote < REMOTES.len());
        }
        for package in &PACKAGES {
            assert!(package.app.is_none_or(|app| app < APPS.len()));
        }
    }
}
