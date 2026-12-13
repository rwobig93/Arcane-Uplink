//! Exception codes of Windows application crashes (NTSTATUS values and the CLR exception code).
//!
//! Sources: every code and `STATUS_*` name is checked against Microsoft Learn "NTSTATUS values"
//! (MS-ERREF 2.3.1). `0xE0434352` is the CLR exception code and has no `STATUS_*` name. The
//! explanations and steps are advice, not Microsoft wording.

use super::{find, CodeEntry};

const MEMORY: &[&str] = &[
    "Update the application and its plug-ins",
    "Repair or reinstall the application",
    "If it happens in several applications, run Windows Memory Diagnostic",
];

pub static EXCEPTIONS: &[CodeEntry] = &[
    CodeEntry {
        code: 0x8000_0003,
        name: Some("STATUS_BREAKPOINT"),
        headline: "A breakpoint or fatal assertion was hit",
        explanation: "The program executed a breakpoint instruction. Applications do this on purpose when they detect an unrecoverable internal error, or when a debugger break was left in.",
        steps: &["Update the application", "Report the crash to the application vendor with the details of this record"],
    },
    CodeEntry {
        code: 0xC000_0005,
        name: Some("STATUS_ACCESS_VIOLATION"),
        headline: "The application read or wrote memory it does not own",
        explanation: "The program touched an invalid memory address. This is usually an application bug, a faulty plug-in or, less often, failing memory.",
        steps: MEMORY,
    },
    CodeEntry {
        code: 0xC000_0006,
        name: Some("STATUS_IN_PAGE_ERROR"),
        headline: "Windows could not read part of a file into memory",
        explanation: "A page of a program, library or memory-mapped file could not be loaded. Typical causes are a failing disk, a flaky USB or network drive, or a file removed while in use.",
        steps: &[
            "Run the application from a local internal drive",
            "Check the disk health and file system (chkdsk, SMART status)",
            "Reinstall the application if the file is damaged",
        ],
    },
    CodeEntry {
        code: 0xC000_001D,
        name: Some("STATUS_ILLEGAL_INSTRUCTION"),
        headline: "The program ran an instruction the processor does not support",
        explanation: "The code uses a CPU instruction this processor lacks, or the code in memory was corrupted.",
        steps: &[
            "Install the build of the application that matches this processor",
            "Run Windows Memory Diagnostic if it happens across applications",
        ],
    },
    CodeEntry {
        code: 0xC000_007B,
        name: Some("STATUS_INVALID_IMAGE_FORMAT"),
        headline: "A 32-bit and a 64-bit component were mixed",
        explanation: "The program or one of its libraries has a format Windows cannot load, commonly a 32-bit program loading a 64-bit library or the reverse, or a damaged file.",
        steps: &[
            "Reinstall the application",
            "Reinstall the matching Visual C++ Redistributable (x86 and x64)",
        ],
    },
    CodeEntry {
        code: 0xC000_0094,
        name: Some("STATUS_INTEGER_DIVIDE_BY_ZERO"),
        headline: "The program divided a whole number by zero",
        explanation: "This is a programming error inside the application.",
        steps: &["Update the application", "Report the crash to the vendor"],
    },
    CodeEntry {
        code: 0xC000_00FD,
        name: Some("STATUS_STACK_OVERFLOW"),
        headline: "The application ran out of stack space",
        explanation: "A function called itself too deeply or used too much stack memory, which is an application bug.",
        steps: &["Update the application", "Report the crash to the vendor"],
    },
    CodeEntry {
        code: 0xC000_0135,
        name: Some("STATUS_DLL_NOT_FOUND"),
        headline: "A library the application needs is missing",
        explanation: "The program could not find a required DLL at startup.",
        steps: &[
            "Reinstall the application",
            "Install the Visual C++ Redistributable or .NET runtime the application requires",
        ],
    },
    CodeEntry {
        code: 0xC000_0142,
        name: Some("STATUS_DLL_INIT_FAILED"),
        headline: "A library failed to start",
        explanation: "A DLL loaded by the program returned an error while initialising. Missing runtimes, blocked components or security software are common causes.",
        steps: &[
            "Reinstall the application and its runtimes",
            "Check whether security software blocks the component",
        ],
    },
    CodeEntry {
        code: 0xC000_0374,
        name: Some("STATUS_HEAP_CORRUPTION"),
        headline: "The application damaged its own memory heap",
        explanation: "Windows detected that the program wrote outside its allocated memory. This is an application or plug-in bug.",
        steps: MEMORY,
    },
    CodeEntry {
        code: 0xC000_0409,
        name: Some("STATUS_STACK_BUFFER_OVERRUN"),
        headline: "The application stopped itself after detecting memory corruption",
        explanation: "This code is also used for fast-fail: the program or runtime found corrupted data (such as a stack overrun) and ended immediately for safety.",
        steps: MEMORY,
    },
    CodeEntry {
        code: 0xC000_0417,
        name: Some("STATUS_INVALID_CRUNTIME_PARAMETER"),
        headline: "The C runtime rejected an invalid argument",
        explanation: "The application passed an invalid value to a C runtime function, which is an application bug.",
        steps: &["Update the application", "Report the crash to the vendor"],
    },
    CodeEntry {
        code: 0xC000_0602,
        name: Some("STATUS_FAIL_FAST_EXCEPTION"),
        headline: "The application ended itself after an unrecoverable error",
        explanation: "The program requested a fail-fast termination because it detected a state it cannot continue from.",
        steps: &["Update the application", "Report the crash to the vendor"],
    },
    CodeEntry {
        code: 0xE043_4352,
        name: None,
        headline: "A .NET application threw an unhandled exception",
        explanation: "The .NET runtime ended the program because an exception was not caught. The exception type in the event message names the cause.",
        steps: &[
            "Read the exception type and message in the details",
            "Update the application and the .NET runtime",
            "Report the exception to the vendor",
        ],
    },
];

pub fn lookup(code: u32) -> Option<&'static CodeEntry> {
    find(EXCEPTIONS, code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_sound() {
        super::super::assert_table_is_sound("exceptions", EXCEPTIONS);
    }

    #[test]
    fn known_codes_resolve() {
        assert_eq!(
            lookup(0xC000_0005).unwrap().name,
            Some("STATUS_ACCESS_VIOLATION")
        );
        assert!(lookup(0xC123_4567).is_none());
    }
}
