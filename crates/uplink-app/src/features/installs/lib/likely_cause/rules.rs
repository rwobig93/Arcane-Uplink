//! The rule table. Within a layer the first matching rule wins, so specific rules come first.

use uplink_proto::installs::ReliabilityKind as Kind;

use super::facts::Facts;
use super::model::Confidence::{High, Medium};
use super::rule::{Condition as When, Layer, OsScope, Produced, Rule};
use super::tables::{hresults, signals};

const CRASH: &[Kind] = &[Kind::Crash];
const CRASH_HANG: &[Kind] = &[Kind::Crash, Kind::Hang];
const BUGCHECK_KINDS: &[Kind] = &[Kind::SystemCrash, Kind::UnexpectedShutdown];

pub static RULES: &[Rule] = &[
    Rule {
        id: "context.dotnet-unhandled",
        layer: Layer::Context,
        kinds: CRASH,
        os: OsScope::Windows,
        when: &[
            When::ProviderIs(".NET Runtime"),
            When::Check(has_dotnet_exception),
        ],
        produce: dotnet_unhandled,
    },
    Rule {
        id: "module.driver",
        layer: Layer::Module,
        kinds: CRASH_HANG,
        os: OsScope::Windows,
        when: &[When::Check(|f| f.is_driver_module())],
        produce: driver_module,
    },
    Rule {
        id: "module.core-library",
        layer: Layer::Module,
        kinds: CRASH,
        os: OsScope::Windows,
        when: &[When::Check(|f| f.is_system_module())],
        produce: core_library,
    },
    Rule {
        id: "module.loaded-component",
        layer: Layer::Module,
        kinds: CRASH_HANG,
        os: OsScope::Windows,
        when: &[When::Check(|f| f.is_loaded_component())],
        produce: loaded_component,
    },
    Rule {
        id: "code.bugcheck",
        layer: Layer::Code,
        kinds: BUGCHECK_KINDS,
        os: OsScope::Windows,
        when: &[When::Check(|f| f.bugcheck_entry().is_some())],
        produce: bugcheck,
    },
    Rule {
        id: "code.exception",
        layer: Layer::Code,
        kinds: CRASH,
        os: OsScope::Windows,
        when: &[When::Check(|f| f.exception_entry().is_some())],
        produce: exception,
    },
    Rule {
        id: "code.update-error",
        layer: Layer::Code,
        kinds: &[Kind::UpdateFailure],
        os: OsScope::Windows,
        when: &[When::Check(|f| {
            f.error_code.and_then(hresults::update_error).is_some()
        })],
        produce: |f| table_cause(f.error_code.and_then(hresults::update_error), Medium),
    },
    Rule {
        id: "code.service-error",
        layer: Layer::Code,
        kinds: &[Kind::ServiceFailure],
        os: OsScope::Windows,
        when: &[When::Check(|f| {
            f.error_code.and_then(hresults::service_error).is_some()
        })],
        produce: |f| table_cause(f.error_code.and_then(hresults::service_error), High),
    },
    Rule {
        id: "code.installer-error",
        layer: Layer::Code,
        kinds: &[Kind::InstallFailure],
        os: OsScope::Windows,
        when: &[When::Check(|f| {
            f.error_code.and_then(hresults::installer_error).is_some()
        })],
        produce: |f| table_cause(f.error_code.and_then(hresults::installer_error), High),
    },
    Rule {
        id: "code.unit-exit-status",
        layer: Layer::Code,
        kinds: &[Kind::ServiceFailure],
        os: OsScope::Linux,
        when: &[
            When::DetailEquals("Result", "exit-code"),
            When::Check(|f| f.exit_status.and_then(signals::exit_status).is_some()),
        ],
        produce: |f| table_cause(f.exit_status.and_then(signals::exit_status), High),
    },
    Rule {
        id: "code.signal",
        layer: Layer::Code,
        kinds: &[Kind::Crash, Kind::ServiceFailure],
        os: OsScope::Linux,
        when: &[When::Check(|f| {
            f.signal.and_then(signals::signal).is_some()
        })],
        produce: |f| table_cause(f.signal.and_then(signals::signal), Medium),
    },
    Rule {
        id: "kind.hang-ui-blocked",
        layer: Layer::Kind,
        kinds: &[Kind::Hang],
        os: OsScope::Windows,
        when: &[When::DetailEquals("Hang type", "Top level window is idle")],
        produce: ui_blocked,
    },
    Rule {
        id: "kind.power-loss",
        layer: Layer::Kind,
        kinds: &[Kind::UnexpectedShutdown],
        os: OsScope::Any,
        when: &[When::Check(|f| f.bugcheck.is_none())],
        produce: power_loss,
    },
    Rule {
        id: "kind.oom-linux",
        layer: Layer::Kind,
        kinds: &[Kind::OutOfMemory],
        os: OsScope::Linux,
        when: &[],
        produce: oom_linux,
    },
    Rule {
        id: "kind.oom-windows",
        layer: Layer::Kind,
        kinds: &[Kind::OutOfMemory],
        os: OsScope::Windows,
        when: &[],
        produce: oom_windows,
    },
    Rule {
        id: "kind.unit-result",
        layer: Layer::Kind,
        kinds: &[Kind::ServiceFailure],
        os: OsScope::Linux,
        when: &[When::DetailEqualsAny(
            "Result",
            &["timeout", "watchdog", "start-limit-hit", "resources"],
        )],
        produce: unit_result,
    },
    Rule {
        id: "kind.hardware-corrected",
        layer: Layer::Kind,
        kinds: &[Kind::HardwareError],
        os: OsScope::Windows,
        when: &[When::DetailEquals("Severity", "Corrected")],
        produce: hardware_corrected,
    },
    Rule {
        id: "kind.hardware-fatal",
        layer: Layer::Kind,
        kinds: &[Kind::HardwareError],
        os: OsScope::Windows,
        when: &[When::DetailEquals("Severity", "Fatal")],
        produce: hardware_fatal,
    },
    Rule {
        id: "kind.disk-error",
        layer: Layer::Kind,
        kinds: &[Kind::DiskError],
        os: OsScope::Windows,
        when: &[],
        produce: disk_error,
    },
];

fn table_cause(
    entry: Option<&'static super::tables::CodeEntry>,
    confidence: super::model::Confidence,
) -> Option<Produced> {
    entry.map(|e| Produced::from_entry(e, confidence))
}

fn has_dotnet_exception(facts: &Facts) -> bool {
    facts.dotnet_exception.is_some()
}

fn dotnet_unhandled(facts: &Facts) -> Option<Produced> {
    let kind = facts.dotnet_exception.as_deref()?;
    Some(Produced::new(
        format!("{} threw an unhandled {kind}", facts.app),
        "The .NET runtime ended the program because an exception was not caught. The exception type names the failure, and the message and stack in the details show where.",
        &[
            "Update the application and the .NET runtime it needs",
            "Report the exception type and stack to the application's vendor",
        ],
        Medium,
    ))
}

fn driver_module(facts: &Facts) -> Option<Produced> {
    let module = facts.module.as_deref()?;
    Some(Produced::new(
        format!("A device driver ({module}) faulted"),
        format!("The fault happened in {module}, a kernel driver. Drivers run with full system access, so a driver fault usually means a buggy, outdated or incompatible driver or the hardware behind it."),
        &[
            "Update the driver from the hardware vendor, or roll back a recent update",
            "If the device is not needed, disable or uninstall it and see whether the problem stops",
        ],
        Medium,
    ))
}

fn core_library(facts: &Facts) -> Option<Produced> {
    let module = facts.module.as_deref()?;
    let violation = facts.exception == Some(0xC000_0005);
    let headline = if violation {
        "Memory access violation inside a Windows core library".to_owned()
    } else {
        format!("The fault surfaced inside a Windows core library ({module})")
    };
    Some(Produced::new(
        headline,
        format!("The failure was reported in {module}, which is part of Windows. That is usually not a Windows defect: the application passed bad data to Windows, so an application bug or a corrupted install is the more likely cause."),
        &[
            "Update or repair the application",
            "Run sfc /scannow if several applications fail the same way",
        ],
        Medium,
    ))
}

fn loaded_component(facts: &Facts) -> Option<Produced> {
    let module = facts.module.as_deref()?;
    Some(Produced::new(
        format!("A component loaded by {} ({module}) caused it", facts.app),
        format!("The fault occurred in {module}, a library that is not part of Windows or of {} itself. Plug-ins, shell extensions, overlays and security or capture hooks load into applications this way.", facts.app),
        &[
            "Update or remove the product that provides this component",
            "Start the application without plug-ins or extensions to confirm",
        ],
        Medium,
    ))
}

fn bugcheck(facts: &Facts) -> Option<Produced> {
    let entry = facts.bugcheck_entry()?;
    let mut produced = Produced::from_entry(entry, High);
    if let Some(name) = entry.name {
        produced.headline = format!("{name}: {}", entry.headline);
    }
    Some(produced)
}

fn exception(facts: &Facts) -> Option<Produced> {
    let entry = facts.exception_entry()?;
    let mut produced = Produced::from_entry(entry, Medium);
    if let Some(name) = entry.name {
        produced.headline = format!("{name}: {}", entry.headline);
    }
    Some(produced)
}

fn ui_blocked(_: &Facts) -> Option<Produced> {
    Some(Produced::new(
        "The window stopped processing messages",
        "The application's user interface thread was blocked, usually by slow work such as disk, network or database access, or by a deadlock.",
        &[
            "Wait a minute before ending the application, it may recover",
            "Check disk and network drives the application was using",
            "Update the application and disable plug-ins",
        ],
        Medium,
    ))
}

fn power_loss(_: &Facts) -> Option<Produced> {
    Some(Produced::new(
        "Power loss, freeze or hard power off",
        "The system restarted without shutting down and without leaving a stop code, so it lost power, froze completely or was switched off by force.",
        &[
            "Check the power supply, cables and any UPS or power strip",
            "Check temperatures for overheating shutdowns",
            "Run Windows Memory Diagnostic and update the BIOS and graphics drivers",
        ],
        Medium,
    ))
}

fn oom_linux(facts: &Facts) -> Option<Produced> {
    let who = facts
        .detail("Process")
        .map(str::to_owned)
        .or_else(|| facts.unit_base())
        .unwrap_or_else(|| facts.app.clone());
    Some(Produced::new(
        format!("The kernel ended {who} after memory ran out"),
        "The out-of-memory killer picked this process because the system, or the memory limit of its control group, was exhausted.",
        &[
            "Reduce the memory the program uses or run fewer programs at once",
            "Add RAM or swap",
            "Set MemoryMax= on services so one cannot starve the rest",
        ],
        Medium,
    ))
}

fn oom_windows(_: &Facts) -> Option<Produced> {
    Some(Produced::new(
        "Windows ran low on virtual memory",
        "Memory and the page file were nearly full, and Windows diagnosed the program using the most memory.",
        &[
            "Close the largest programs or restart one that leaks memory",
            "Let Windows manage the page file size, or increase it",
            "Add RAM if this happens during normal use",
        ],
        Medium,
    ))
}

fn unit_result(facts: &Facts) -> Option<Produced> {
    let (headline, explanation, steps): (&str, &str, &[&str]) = match facts.detail("Result")? {
        "timeout" => (
            "The unit did not start or stop in time",
            "systemd waited longer than TimeoutStartSec= or TimeoutStopSec= and gave up.",
            &["Look at the unit's log for what it was waiting on", "Raise the timeout if the program legitimately needs longer"],
        ),
        "watchdog" => (
            "The unit stopped answering its watchdog",
            "The service did not send its keep-alive within WatchdogSec=, so systemd treated it as hung.",
            &["Look at the unit's log before the failure", "Check the system for overload at that time"],
        ),
        "start-limit-hit" => (
            "The unit restarted too often and systemd stopped trying",
            "The unit failed repeatedly within StartLimitIntervalSec=, which exceeds StartLimitBurst=.",
            &["Find the first failure in the unit's log", "Fix its cause, then run systemctl reset-failed <unit>"],
        ),
        _ => (
            "The unit failed to get the resources it needed",
            "systemd could not set up something the unit requires, such as a process, memory or a file descriptor.",
            &["Check system limits and free memory", "Read the journal lines around the failure"],
        ),
    };
    Some(Produced::new(headline, explanation, steps, Medium))
}

fn hardware_corrected(facts: &Facts) -> Option<Produced> {
    let part = facts.detail("Component").unwrap_or("A hardware component");
    Some(Produced::new(
        format!("{part} reported an error that the hardware corrected"),
        "A corrected error was fixed by the hardware without data loss. Occasional ones are normal; a steady stream suggests a part is starting to fail.",
        &[
            "Note how often it repeats; ignore single events",
            "Update the BIOS and chipset drivers",
            "Test memory and check cooling if the count keeps growing",
        ],
        Medium,
    ))
}

fn hardware_fatal(facts: &Facts) -> Option<Produced> {
    let part = facts.detail("Component").unwrap_or("A hardware component");
    Some(Produced::new(
        format!("{part} reported an uncorrectable hardware error"),
        "The hardware found an error it could not fix, which usually ends in a restart or stop error.",
        &[
            "Check temperatures and remove overclocks",
            "Update the BIOS and chipset drivers",
            "Run hardware diagnostics for the processor, memory and the device named in the details",
        ],
        Medium,
    ))
}

fn disk_error(facts: &Facts) -> Option<Produced> {
    let device = facts.detail("Device").unwrap_or("a disk");
    Some(Produced::new(
        format!("Windows had trouble reading or writing {device}"),
        "The storage stack reported an I/O or file system error. Failing disks, loose cables, controller problems and unclean removals cause these.",
        &[
            "Back up important data now",
            "Check the disk's SMART health and its cables or port",
            "Run chkdsk on the affected volume",
        ],
        Medium,
    ))
}
