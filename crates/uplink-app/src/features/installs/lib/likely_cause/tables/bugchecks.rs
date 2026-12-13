//! Windows bug check (stop) codes, named as in the Microsoft bug check code reference.

use super::{find, CodeEntry};

const DRIVER: &[&str] = &[
    "Update or roll back recently changed drivers, starting with graphics, network and storage",
    "Open the memory dump (C:\\Windows\\Minidump or C:\\Windows\\MEMORY.DMP) in WinDbg and run !analyze -v to name the driver",
];
const MEMORY: &[&str] = &[
    "Run Windows Memory Diagnostic or MemTest86",
    "Remove memory overclock or XMP profiles and test one module at a time",
    "Update the BIOS and chipset drivers",
];
const DISK: &[&str] = &[
    "Check the disk health (SMART status) and back up important data",
    "Run chkdsk on the system drive and check cables and the storage controller",
];
const GPU: &[&str] = &[
    "Do a clean install of the latest graphics driver",
    "Check GPU temperature and remove any GPU overclock",
];
const HARDWARE: &[&str] = &[
    "Check temperatures and remove CPU, memory or GPU overclocks",
    "Update the BIOS and chipset drivers",
    "Run hardware diagnostics for the processor and memory",
];

pub static BUGCHECKS: &[CodeEntry] = &[
    CodeEntry { code: 0x0A, name: Some("IRQL_NOT_LESS_OR_EQUAL"), headline: "Kernel code touched memory it was not allowed to at that moment", explanation: "A driver or the kernel accessed invalid memory at too high an interrupt level. A faulty driver is the usual cause, failing memory is the second.", steps: DRIVER },
    CodeEntry { code: 0x1A, name: Some("MEMORY_MANAGEMENT"), headline: "Windows found a serious memory management error", explanation: "The memory manager hit a fatal inconsistency. Failing RAM and faulty drivers are the most common causes.", steps: MEMORY },
    CodeEntry { code: 0x1E, name: Some("KMODE_EXCEPTION_NOT_HANDLED"), headline: "A kernel-mode program raised an exception nothing handled", explanation: "A driver or kernel component raised an exception that was not caught. Look for the driver named in the dump.", steps: DRIVER },
    CodeEntry { code: 0x24, name: Some("NTFS_FILE_SYSTEM"), headline: "The NTFS file system driver hit a fatal problem", explanation: "Causes include a corrupted file system, a failing disk, or a filter driver such as antivirus or backup software.", steps: DISK },
    CodeEntry { code: 0x3B, name: Some("SYSTEM_SERVICE_EXCEPTION"), headline: "An exception occurred while switching from user mode to kernel mode", explanation: "Often a graphics driver or a security product that hooks the kernel.", steps: DRIVER },
    CodeEntry { code: 0x41, name: Some("MUST_SUCCEED_POOL_EMPTY"), headline: "The kernel ran out of a reserved memory pool", explanation: "The system could not satisfy a request for kernel memory it cannot do without, which points to a driver leaking memory.", steps: DRIVER },
    CodeEntry { code: 0x4E, name: Some("PFN_LIST_CORRUPT"), headline: "The list of physical memory pages is corrupted", explanation: "Typically a driver passed a bad memory descriptor, or the RAM is failing.", steps: MEMORY },
    CodeEntry { code: 0x50, name: Some("PAGE_FAULT_IN_NONPAGED_AREA"), headline: "Windows referenced system memory that does not exist or is invalid", explanation: "Faulty RAM, a failing driver or service, or antivirus software can cause this.", steps: MEMORY },
    CodeEntry { code: 0x7A, name: Some("KERNEL_DATA_INPAGE_ERROR"), headline: "Windows could not read kernel data from disk into memory", explanation: "A failing disk, loose cable, faulty storage controller or bad RAM can all cause this.", steps: DISK },
    CodeEntry { code: 0x7B, name: Some("INACCESSIBLE_BOOT_DEVICE"), headline: "Windows lost access to the system drive during startup", explanation: "Commonly follows a storage driver or controller mode change (AHCI, RAID, NVMe), a disk fault or a file system problem.", steps: &["Revert the recent storage or BIOS controller-mode change", "Check cables and disk health", "Boot Windows Recovery and run startup repair or chkdsk"] },
    CodeEntry { code: 0x7E, name: Some("SYSTEM_THREAD_EXCEPTION_NOT_HANDLED"), headline: "A system thread raised an exception nothing handled", explanation: "Frequently caused by a driver, and the dump names the module that failed.", steps: DRIVER },
    CodeEntry { code: 0x7F, name: Some("UNEXPECTED_KERNEL_MODE_TRAP"), headline: "The processor raised a trap the kernel could not handle", explanation: "Hardware faults are the usual cause, mostly RAM, and sometimes overheating, overclocking or an incompatible driver.", steps: HARDWARE },
    CodeEntry { code: 0x9F, name: Some("DRIVER_POWER_STATE_FAILURE"), headline: "A driver did not finish a power state change in time", explanation: "Usually happens while sleeping, waking or shutting down, and points to a driver that does not handle power transitions correctly.", steps: &["Update drivers for the devices involved, especially network, storage and USB", "Disable fast startup and test sleep again", "Check the device named in the dump for firmware updates"] },
    CodeEntry { code: 0xA0, name: Some("INTERNAL_POWER_ERROR"), headline: "The power policy manager hit a fatal error", explanation: "Related to power management, often a firmware or driver problem during sleep or hibernation.", steps: &["Update the BIOS and chipset drivers", "Disable hibernation and fast startup to test"] },
    CodeEntry { code: 0xC2, name: Some("BAD_POOL_CALLER"), headline: "A driver made an invalid memory pool request", explanation: "A kernel-mode driver or process asked for or released pool memory incorrectly.", steps: DRIVER },
    CodeEntry { code: 0xC4, name: Some("DRIVER_VERIFIER_DETECTED_VIOLATION"), headline: "Driver Verifier caught a driver breaking a rule", explanation: "Driver Verifier is switched on and found a violation, so the named driver has a bug.", steps: &["Update or remove the driver named in the dump", "Turn off Driver Verifier (verifier /reset) if it was enabled for a test"] },
    CodeEntry { code: 0xC5, name: Some("DRIVER_CORRUPTED_EXPOOL"), headline: "Kernel memory was touched at a bad moment, pointing to a corrupted pool", explanation: "A driver accessed invalid memory at too high an interrupt level, often after the system memory pool was damaged.", steps: DRIVER },
    CodeEntry { code: 0xCE, name: Some("DRIVER_UNLOADED_WITHOUT_CANCELLING_PENDING_OPERATIONS"), headline: "A driver unloaded while work was still pending", explanation: "The driver did not cancel its timers, callbacks or requests before it was removed.", steps: DRIVER },
    CodeEntry { code: 0xD1, name: Some("DRIVER_IRQL_NOT_LESS_OR_EQUAL"), headline: "A driver accessed memory it should not have", explanation: "A driver touched pageable memory at too high an interrupt level. The driver is almost always the cause, often a network, graphics or antivirus driver.", steps: DRIVER },
    CodeEntry { code: 0xD5, name: Some("DRIVER_PAGE_FAULT_IN_FREED_SPECIAL_POOL"), headline: "A driver used memory after freeing it", explanation: "Special pool caught a driver referencing memory it had already released.", steps: DRIVER },
    CodeEntry { code: 0xE2, name: Some("MANUALLY_INITIATED_CRASH"), headline: "The crash was triggered on purpose", explanation: "A person or tool forced this stop, for example with the keyboard crash shortcut or a debugging tool. It does not indicate a fault.", steps: &["No repair is needed; check whether someone triggered the crash deliberately"] },
    CodeEntry { code: 0xEA, name: Some("THREAD_STUCK_IN_DEVICE_DRIVER"), headline: "A device driver kept the processor busy and never returned", explanation: "Usually the graphics driver or GPU waiting on hardware that does not answer.", steps: GPU },
    CodeEntry { code: 0xEF, name: Some("CRITICAL_PROCESS_DIED"), headline: "A process Windows cannot run without ended", explanation: "A critical system process terminated. Causes include corrupted system files, bad drivers, failing disk or memory.", steps: &["Run sfc /scannow and DISM /Online /Cleanup-Image /RestoreHealth", "Remove recently installed drivers or updates", "Check disk and memory health"] },
    CodeEntry { code: 0xF4, name: Some("CRITICAL_OBJECT_TERMINATION"), headline: "A process or thread essential to Windows ended unexpectedly", explanation: "Often points to storage hardware or a cable failing, so the system could not keep a critical process alive.", steps: DISK },
    CodeEntry { code: 0xFC, name: Some("ATTEMPTED_EXECUTE_OF_NOEXECUTE_MEMORY"), headline: "Code ran from memory that is marked not executable", explanation: "A driver bug or damaged memory led the kernel to run data as code.", steps: DRIVER },
    CodeEntry { code: 0xFE, name: Some("BUGCODE_USB_DRIVER"), headline: "The USB stack or a USB device failed", explanation: "A USB driver or attached device misbehaved badly enough to stop Windows.", steps: &["Unplug USB devices and add them back one at a time", "Update USB controller and device drivers", "Try other ports and cables"] },
    CodeEntry { code: 0x101, name: Some("CLOCK_WATCHDOG_TIMEOUT"), headline: "A processor core stopped responding", explanation: "A secondary processor did not handle its clock interrupt in time. Firmware, CPU overclocking or virtualisation problems are typical causes.", steps: HARDWARE },
    CodeEntry { code: 0x109, name: Some("CRITICAL_STRUCTURE_CORRUPTION"), headline: "Windows detected corruption of protected kernel data", explanation: "A driver, failing memory or tampering altered code or data the kernel protects.", steps: MEMORY },
    CodeEntry { code: 0x116, name: Some("VIDEO_TDR_FAILURE"), headline: "The graphics driver hung and could not recover", explanation: "Windows tried to reset the display driver after it stopped responding and the reset failed.", steps: GPU },
    CodeEntry { code: 0x117, name: Some("VIDEO_TDR_TIMEOUT_DETECTED"), headline: "The graphics driver stopped responding in time", explanation: "The display driver did not finish its work within the allowed time and Windows could not recover it.", steps: GPU },
    CodeEntry { code: 0x119, name: Some("VIDEO_SCHEDULER_INTERNAL_ERROR"), headline: "The graphics scheduler found a fatal violation", explanation: "The GPU scheduler hit an internal error, which points to the graphics driver or the GPU hardware.", steps: GPU },
    CodeEntry { code: 0x124, name: Some("WHEA_UNCORRECTABLE_ERROR"), headline: "The hardware reported a fatal error", explanation: "The processor, memory, cache or a PCIe device reported an uncorrectable error through Windows Hardware Error Architecture.", steps: HARDWARE },
    CodeEntry { code: 0x133, name: Some("DPC_WATCHDOG_VIOLATION"), headline: "A driver spent too long in a deferred procedure call", explanation: "A driver, frequently storage or firmware related, kept the processor busy too long. Old SSD firmware and storage drivers are common culprits.", steps: &["Update the SSD firmware and the storage controller driver", "Update the BIOS and chipset drivers", "Update network and graphics drivers"] },
    CodeEntry { code: 0x139, name: Some("KERNEL_SECURITY_CHECK_FAILURE"), headline: "The kernel found a corrupted critical data structure", explanation: "A driver or failing memory corrupted data the kernel checks for integrity.", steps: DRIVER },
    CodeEntry { code: 0x13A, name: Some("KERNEL_MODE_HEAP_CORRUPTION"), headline: "A kernel heap was found damaged", explanation: "A driver wrote outside the memory it allocated, or the RAM is failing.", steps: DRIVER },
    CodeEntry { code: 0x154, name: Some("UNEXPECTED_STORE_EXCEPTION"), headline: "The store component hit an unexpected exception", explanation: "Often a failing SSD or disk, or a storage filter driver such as antivirus software.", steps: DISK },
    CodeEntry { code: 0x1000_007E, name: Some("SYSTEM_THREAD_EXCEPTION_NOT_HANDLED_M"), headline: "A system thread raised an exception nothing handled", explanation: "A variant of stop code 0x7E, frequently caused by a driver; the dump names the module that failed.", steps: DRIVER },
];

pub fn lookup(code: u32) -> Option<&'static CodeEntry> {
    find(BUGCHECKS, code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_sound() {
        super::super::assert_table_is_sound("bugchecks", BUGCHECKS);
        assert!(BUGCHECKS.iter().all(|e| e.name.is_some()));
    }

    #[test]
    fn names_match_the_code_reference() {
        assert_eq!(lookup(0x133).unwrap().name, Some("DPC_WATCHDOG_VIOLATION"));
        assert_eq!(
            lookup(0xD1).unwrap().name,
            Some("DRIVER_IRQL_NOT_LESS_OR_EQUAL")
        );
        assert!(lookup(0xDEAD_BEEF).is_none());
    }
}
