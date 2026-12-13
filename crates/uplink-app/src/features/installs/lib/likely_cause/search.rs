//! Builds the web search terms for a record. Only generic identifiers reach a term: no paths,
//! process ids, user names or fault offsets.

use uplink_proto::installs::ReliabilityKind;

use super::facts::{Facts, Os};
use super::model::{SearchPlan, SearchTerm};
use super::tables::{hresults, signals};

/// The most terms a plan holds; longer queries stop matching anything.
pub const MAX_TERMS: usize = 6;

impl SearchPlan {
    /// Terms in priority order, quoted where an exact match matters.
    pub fn for_event(facts: &Facts) -> Self {
        let mut plan = Builder::default();
        match (facts.os, facts.kind()) {
            (Os::Windows, ReliabilityKind::Crash | ReliabilityKind::Hang) => {
                windows_app(facts, &mut plan)
            }
            (Os::Windows, ReliabilityKind::SystemCrash | ReliabilityKind::UnexpectedShutdown) => {
                bugcheck(facts, &mut plan);
            }
            (Os::Windows, ReliabilityKind::ServiceFailure) => {
                plan.quoted(facts.app.as_str());
                plan.plain("error");
                plan.code(facts.error_code, hresults::service_error);
                plan.plain("windows service");
            }
            (Os::Windows, ReliabilityKind::UpdateFailure) => {
                plan.code(facts.error_code, hresults::update_error);
                plan.plain("windows update");
            }
            (Os::Windows, ReliabilityKind::InstallFailure) => {
                plan.plain("msi error");
                if let Some(code) = facts.error_code {
                    plan.plain(code.to_string());
                }
                plan.quoted(facts.app.as_str());
            }
            (Os::Windows, ReliabilityKind::HardwareError) => {
                plan.plain("WHEA");
                if let Some(component) = facts.detail("Component") {
                    plan.quoted(component);
                }
                plan.plain("hardware error event log");
            }
            (Os::Windows, ReliabilityKind::DiskError) => plan.plain("windows disk error event log"),
            (Os::Windows, ReliabilityKind::OutOfMemory) => {
                plan.plain("windows low virtual memory resource exhaustion");
            }
            (Os::Linux, _) => linux(facts, &mut plan),
        }
        plan.finish()
    }
}

fn windows_app(facts: &Facts, plan: &mut Builder) {
    plan.quoted(facts.app.as_str());
    if let Some(code) = facts.exception {
        plan.quoted(format!("0x{code:08X}"));
    }
    if let Some(module) = &facts.module {
        plan.quoted(module.as_str());
    }
    if let Some(name) = facts.exception_entry().and_then(|e| e.name) {
        plan.plain(name);
    }
    if let Some(kind) = &facts.dotnet_exception {
        plan.plain(kind.as_str());
    }
}

fn bugcheck(facts: &Facts, plan: &mut Builder) {
    if let Some(name) = facts.bugcheck_entry().and_then(|e| e.name) {
        plan.plain(name);
    }
    if let Some(code) = facts.bugcheck {
        plan.plain(format!("0x{code:X}"));
    }
    plan.plain("windows stop code");
    if let Some(module) = facts.module.as_deref().filter(|m| m.ends_with(".sys")) {
        plan.plain(module);
    }
}

fn linux(facts: &Facts, plan: &mut Builder) {
    let subject = facts
        .unit_base()
        .or_else(|| facts.detail("Process").map(str::to_owned))
        .unwrap_or_else(|| facts.app.clone());
    match facts.kind() {
        ReliabilityKind::OutOfMemory => {
            plan.quoted(subject);
            plan.plain("linux oom killer");
        }
        ReliabilityKind::UnexpectedShutdown | ReliabilityKind::SystemCrash => {
            plan.plain("linux unexpected shutdown kernel panic journalctl");
        }
        _ => {
            plan.quoted(subject);
            if let Some(name) = facts.signal.and_then(signals::signal).and_then(|e| e.name) {
                plan.plain(name);
                plan.plain("linux systemd coredump");
            } else if let Some(status) = facts.exit_status {
                match signals::exit_status(status).and_then(|e| e.name) {
                    Some(name) if status >= 200 => {
                        plan.plain(format!("status={status}/{name} systemd"))
                    }
                    _ => plan.plain(format!("exit status {status} systemd")),
                }
            } else if let Some(package) = facts.package_name() {
                plan.quoted(package);
            }
        }
    }
}

#[derive(Default)]
struct Builder {
    terms: Vec<SearchTerm>,
}

impl Builder {
    fn plain(&mut self, text: impl Into<String>) {
        self.push(SearchTerm::plain(text));
    }

    fn quoted(&mut self, text: impl Into<String>) {
        self.push(SearchTerm::quoted(text));
    }

    /// The code as `0x80073D02` plus its symbolic name when the table has one.
    fn code(
        &mut self,
        code: Option<u32>,
        lookup: fn(u32) -> Option<&'static super::tables::CodeEntry>,
    ) {
        let Some(code) = code else { return };
        self.plain(if code > 0xFFFF {
            format!("0x{code:08X}")
        } else {
            code.to_string()
        });
        if let Some(name) = lookup(code).and_then(|e| e.name) {
            self.plain(name);
        }
    }

    fn push(&mut self, term: SearchTerm) {
        let text = term.text.trim();
        if text.is_empty() || is_machine_specific(text) || self.terms.iter().any(|t| t.text == text)
        {
            return;
        }
        self.terms.push(SearchTerm {
            text: text.to_owned(),
            quoted: term.quoted,
        });
    }

    fn finish(mut self) -> SearchPlan {
        self.terms.truncate(MAX_TERMS);
        SearchPlan { terms: self.terms }
    }
}

/// Paths and user-host style names identify one machine and only narrow a search to nothing.
fn is_machine_specific(text: &str) -> bool {
    text.contains(['\\', '@']) || text.split_whitespace().any(|word| word.starts_with('/'))
}
