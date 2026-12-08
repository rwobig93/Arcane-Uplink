//! [`ProcessKey`] -> [`AppRef`] + [`AppIdentity`] attribution. Runs off the
//! event path (on a blocking thread from the pump): image path, hosted
//! services, optional cached Authenticode signer, and the process start time
//! as `first_seen`.
//!
//! A process started by a known parent is displayed as `git.exe via
//! powershell.exe`; the identity and `AppRef.pid` stay the process's own.
//!
//! A key whose image path cannot be read is pending: the lookup is retried
//! on later calls for up to [`AppAttributor::PENDING_LIMIT`], then (or as
//! soon as the process is known to be gone) the key falls back to the shared
//! unknown-process identity instead of a per-pid placeholder. Every key with
//! traffic is presented again at the next rollup flush (the pump holds its
//! buckets back while it is pending), so pending entries always drain.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use uplink_core::identity::{AppIdentity, ProcessKey, UNKNOWN_PROCESS_ID, UNKNOWN_PROCESS_NAME};
use uplink_core::time::{self as core_time, Timestamp};
use uplink_proto::network::AppRef;

use super::process::{
    ImageLookupFailure, ProcessInfoProvider, SystemProcessRule, Win32ProcessInfo,
};
use super::services::ServiceMap;
use super::signer::{authenticode_signer, SignerCache};
use crate::error::SourceError;

pub type ServiceLoader = Box<dyn FnMut() -> Result<ServiceMap, SourceError> + Send>;
pub type SignerVerifier = Box<dyn FnMut(&str) -> Option<String> + Send>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribution {
    pub app: AppRef,
    pub identity: AppIdentity,
}

/// A key whose image lookup failed and is still being retried.
#[derive(Debug, Clone, Copy)]
struct PendingLookup {
    first_failure: Instant,
    last_attempt: Instant,
    attempts: u32,
}

/// Rate-limited `debug!` for failed image lookups: at most
/// [`Self::PER_WINDOW`] lines per [`Self::WINDOW`], then one summary line
/// with the number left out.
#[derive(Debug, Default)]
struct LookupFailureLog {
    window_start: Option<Instant>,
    logged: u32,
    suppressed: u32,
}

impl LookupFailureLog {
    const WINDOW: Duration = Duration::from_secs(60);
    const PER_WINDOW: u32 = 10;

    fn record(&mut self, key: ProcessKey, failure: ImageLookupFailure, attempt: u32, now: Instant) {
        let expired = self
            .window_start
            .is_none_or(|start| now.saturating_duration_since(start) >= Self::WINDOW);
        if expired {
            if self.suppressed > 0 {
                tracing::debug!(
                    suppressed = self.suppressed,
                    "further process image lookups failed"
                );
            }
            self.window_start = Some(now);
            self.logged = 0;
            self.suppressed = 0;
        }
        if self.logged < Self::PER_WINDOW {
            self.logged += 1;
            tracing::debug!(pid = key.pid, attempt, %failure, "process image lookup failed");
        } else {
            self.suppressed += 1;
        }
    }
}

pub struct AppAttributor {
    processes: Box<dyn ProcessInfoProvider>,
    load_services: ServiceLoader,
    verify_signer: Option<SignerVerifier>,
    signers: SignerCache,
    services: ServiceMap,
    services_loaded_at: Option<Instant>,
    by_process: HashMap<ProcessKey, Attribution>,
    pending: HashMap<ProcessKey, PendingLookup>,
    failures: LookupFailureLog,
    system_rule: SystemProcessRule,
}

impl AppAttributor {
    pub const SERVICE_REFRESH: Duration = Duration::from_secs(30);
    /// Faster refresh when a PID has no services (it may be a new service).
    pub const SERVICE_MISS_REFRESH: Duration = Duration::from_secs(5);
    pub const MAX_PROCESSES: usize = 16_384;
    /// How long a failed image lookup is retried before the key falls back
    /// to the unknown-process identity.
    pub const PENDING_LIMIT: Duration = Duration::from_secs(30);
    /// Minimum gap between two lookups of the same pending key.
    pub const RETRY_INTERVAL: Duration = Duration::from_secs(1);

    pub fn new(
        processes: Box<dyn ProcessInfoProvider>,
        load_services: ServiceLoader,
        verify_signer: Option<SignerVerifier>,
    ) -> Self {
        Self {
            processes,
            load_services,
            verify_signer,
            signers: SignerCache::default(),
            services: ServiceMap::default(),
            services_loaded_at: None,
            by_process: HashMap::new(),
            pending: HashMap::new(),
            failures: LookupFailureLog::default(),
            system_rule: SystemProcessRule::from_env(),
        }
    }

    /// Replaces the `%SystemRoot%`-based rule taken from the environment.
    pub fn with_system_rule(mut self, rule: SystemProcessRule) -> Self {
        self.system_rule = rule;
        self
    }

    /// Win32-backed attributor; `resolve_signers` enables `WinVerifyTrust`.
    pub fn windows(resolve_signers: bool) -> Self {
        let verify: Option<SignerVerifier> = if resolve_signers {
            Some(Box::new(authenticode_signer))
        } else {
            None
        };
        Self::new(
            Box::new(Win32ProcessInfo),
            Box::new(ServiceMap::load),
            verify,
        )
    }

    /// The final attribution of `key`; `None` while it is unseen or pending.
    pub fn get(&self, key: &ProcessKey) -> Option<&Attribution> {
        self.by_process.get(key)
    }

    /// `true` while `key`'s image lookup has failed but is still retried.
    pub fn is_pending(&self, key: &ProcessKey) -> bool {
        self.pending.contains_key(key)
    }

    /// Attributes every key not attributed yet, retrying pending ones;
    /// returns the identities to upsert (the shared unknown identity at most
    /// once). A PID reused by a new process has a different key and is
    /// attributed afresh.
    pub fn resolve_all(
        &mut self,
        keys: impl IntoIterator<Item = ProcessKey>,
        now: Instant,
    ) -> Vec<AppIdentity> {
        let mut created = Vec::new();
        let mut unknown_created = false;
        for key in keys {
            if self.by_process.contains_key(&key) {
                continue;
            }
            if self.pending.get(&key).is_some_and(|pending| {
                now.saturating_duration_since(pending.last_attempt) < Self::RETRY_INTERVAL
            }) {
                continue;
            }
            if self.by_process.len() >= Self::MAX_PROCESSES {
                self.by_process.clear();
            }
            let Some(attribution) = self.attribute(key, now) else {
                continue;
            };
            let unknown = AppIdentity::is_unknown_id(&attribution.identity.id);
            if !(unknown && unknown_created) {
                created.push(attribution.identity.clone());
            }
            unknown_created |= unknown;
            self.by_process.insert(key, attribution);
        }
        created
    }

    fn refresh_services(&mut self, pid: u32, now: Instant) {
        let stale = match self.services_loaded_at {
            None => true,
            Some(at) => {
                let age = now.saturating_duration_since(at);
                age >= Self::SERVICE_REFRESH
                    || (self.services.services(pid).is_empty() && age >= Self::SERVICE_MISS_REFRESH)
            }
        };
        if stale {
            if let Ok(map) = (self.load_services)() {
                self.services = map;
            }
            self.services_loaded_at = Some(now);
        }
    }

    /// `None` while the image lookup has failed but may still succeed.
    fn attribute(&mut self, key: ProcessKey, now: Instant) -> Option<Attribution> {
        self.refresh_services(key.pid, now);
        let services = self.services.services(key.pid).to_vec();
        let image = match self.processes.lookup_image(key) {
            Ok(path) => Some(path),
            Err(failure) => {
                let attempt = self.pending.get(&key).map_or(1, |p| p.attempts + 1);
                self.failures.record(key, failure, attempt, now);
                // Service hosts and the System pseudo-processes have a stable
                // identity without an image path.
                if services.is_empty() && system_process_name(key.pid).is_none() {
                    if self.keep_pending(key, failure, now) {
                        return None;
                    }
                    self.pending.remove(&key);
                    return Some(unknown_attribution(key));
                }
                None
            }
        };
        self.pending.remove(&key);
        let windows_service = self.services.identity_service(key.pid);
        let exe_path = match (&image, services.is_empty()) {
            (Some(path), _) => path.clone(),
            // Service host whose image is inaccessible: identity comes from
            // the service name alone, stable across restarts.
            (None, false) => String::new(),
            (None, true) => system_process_name(key.pid).unwrap_or_default().to_string(),
        };
        let signer = match (&image, self.verify_signer.as_mut()) {
            (Some(path), Some(verify)) => self.signers.get_or_verify(path, |p| verify(p)),
            _ => None,
        };
        let seen_at = core_time::now();
        let first_seen = filetime_to_timestamp(key.start_time_ticks).unwrap_or(seen_at);
        let mut identity = AppIdentity::new(exe_path, windows_service, None, first_seen);
        identity.signer = signer;
        identity.last_seen = seen_at;
        let mut display = display_name(&services, image.as_deref(), key.pid);
        if services.is_empty() && image.is_some() {
            if let Some(parent) = self.processes.parent_name(key) {
                display = with_parent(display, &parent);
            }
        }
        let token_sid = self.processes.token_user_sid(key);
        let system_process =
            self.system_rule
                .classify(key.pid, token_sid.as_deref(), image.as_deref());
        let app = AppRef {
            app_identity_id: identity.id.clone(),
            display_name: display,
            exe_path: image,
            pid: Some(key.pid),
            services,
            systemd_unit: None,
            system_process,
        };
        Some(Attribution { app, identity })
    }

    /// Records a failed lookup; `false` once retrying is pointless (the
    /// process is gone) or the retry window is over.
    fn keep_pending(&mut self, key: ProcessKey, failure: ImageLookupFailure, now: Instant) -> bool {
        if failure.is_gone() {
            return false;
        }
        if self.pending.len() >= Self::MAX_PROCESSES && !self.pending.contains_key(&key) {
            self.pending.clear();
        }
        let pending = self.pending.entry(key).or_insert(PendingLookup {
            first_failure: now,
            last_attempt: now,
            attempts: 0,
        });
        pending.attempts += 1;
        pending.last_attempt = now;
        now.saturating_duration_since(pending.first_failure) < Self::PENDING_LIMIT
    }
}

/// Fixed names of the pseudo-processes whose image path is never readable.
fn system_process_name(pid: u32) -> Option<&'static str> {
    match pid {
        0 => Some("System Idle Process"),
        4 => Some("System"),
        _ => None,
    }
}

fn unknown_attribution(key: ProcessKey) -> Attribution {
    Attribution {
        app: unknown_app_ref(&key),
        identity: AppIdentity::unknown(core_time::now()),
    }
}

/// App reference for a key that is not attributed (yet): the shared
/// unknown-process identity, keeping the live pid for display.
pub fn unknown_app_ref(key: &ProcessKey) -> AppRef {
    AppRef {
        app_identity_id: UNKNOWN_PROCESS_ID.to_string(),
        display_name: UNKNOWN_PROCESS_NAME.to_string(),
        exe_path: None,
        pid: Some(key.pid),
        services: Vec::new(),
        systemd_unit: None,
        system_process: false,
    }
}

fn display_name(services: &[String], image: Option<&str>, pid: u32) -> String {
    if let [service] = services {
        return service.clone();
    }
    if let Some(name) = image
        .and_then(|image| Path::new(image).file_name())
        .and_then(|name| name.to_str())
    {
        return name.to_string();
    }
    if !services.is_empty() {
        return services.join(", ");
    }
    system_process_name(pid)
        .unwrap_or(UNKNOWN_PROCESS_NAME)
        .to_string()
}

/// Parents that start most programs; naming them adds nothing.
const LAUNCHER_PARENTS: [&str; 6] = [
    "explorer.exe",
    "services.exe",
    "svchost.exe",
    "userinit.exe",
    "wininit.exe",
    "winlogon.exe",
];

/// `git.exe via powershell.exe`; unchanged for a launcher parent or one with
/// the same name (a browser's child processes).
fn with_parent(display: String, parent: &str) -> String {
    let parent = parent.trim();
    if parent.is_empty()
        || parent.eq_ignore_ascii_case(&display)
        || LAUNCHER_PARENTS
            .iter()
            .any(|launcher| launcher.eq_ignore_ascii_case(parent))
    {
        return display;
    }
    format!("{display} via {parent}")
}

/// FILETIME ticks (process creation time) -> [`Timestamp`]; `None` for 0.
pub fn filetime_to_timestamp(ticks: u64) -> Option<Timestamp> {
    if ticks == 0 {
        return None;
    }
    let nanos = (i128::from(ticks) - 116_444_736_000_000_000) * 100;
    Timestamp::from_unix_timestamp_nanos(nanos).ok()
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::sync::{Arc, Mutex};

    use super::*;

    /// Image paths and start times per pid; pids in `denied` fail with an
    /// access-denied style error until removed.
    #[derive(Default)]
    struct FakeProcesses {
        images: Mutex<HashMap<u32, String>>,
        starts: Mutex<HashMap<u32, u64>>,
        denied: Mutex<HashSet<u32>>,
        parents: Mutex<HashMap<u32, String>>,
        tokens: Mutex<HashMap<u32, String>>,
    }

    impl FakeProcesses {
        fn spawn(&self, pid: u32, start: u64, image: &str, denied: bool) {
            self.images.lock().unwrap().insert(pid, image.to_string());
            self.starts.lock().unwrap().insert(pid, start);
            if denied {
                self.denied.lock().unwrap().insert(pid);
            }
        }

        fn allow(&self, pid: u32) {
            self.denied.lock().unwrap().remove(&pid);
        }

        fn exit(&self, pid: u32) {
            self.images.lock().unwrap().remove(&pid);
            self.starts.lock().unwrap().remove(&pid);
        }
    }

    struct Shared(Arc<FakeProcesses>);

    impl ProcessInfoProvider for Shared {
        fn start_time_ticks(&self, pid: u32) -> Option<u64> {
            self.0.starts.lock().unwrap().get(&pid).copied()
        }

        fn image_path(&self, pid: u32) -> Option<String> {
            self.lookup_image(ProcessKey {
                pid,
                start_time_ticks: 0,
            })
            .ok()
        }

        fn parent_name(&self, key: ProcessKey) -> Option<String> {
            self.0.parents.lock().unwrap().get(&key.pid).cloned()
        }

        fn token_user_sid(&self, key: ProcessKey) -> Option<String> {
            self.0.tokens.lock().unwrap().get(&key.pid).cloned()
        }

        fn lookup_image(&self, key: ProcessKey) -> Result<String, ImageLookupFailure> {
            match self.start_time_ticks(key.pid) {
                None => return Err(ImageLookupFailure::Gone),
                Some(start) if key.start_time_ticks != 0 && start != key.start_time_ticks => {
                    return Err(ImageLookupFailure::Gone)
                }
                Some(_) => {}
            }
            if self.0.denied.lock().unwrap().contains(&key.pid) {
                return Err(ImageLookupFailure::Open(5));
            }
            self.0
                .images
                .lock()
                .unwrap()
                .get(&key.pid)
                .cloned()
                .ok_or(ImageLookupFailure::Unavailable)
        }
    }

    fn attributor(fake: &Arc<FakeProcesses>) -> AppAttributor {
        AppAttributor::new(
            Box::new(Shared(Arc::clone(fake))),
            Box::new(|| Ok(ServiceMap::default())),
            None,
        )
    }

    fn key(pid: u32, start: u64) -> ProcessKey {
        ProcessKey {
            pid,
            start_time_ticks: start,
        }
    }

    #[test]
    fn a_pending_key_resolves_once_its_image_becomes_readable() {
        let fake = Arc::new(FakeProcesses::default());
        fake.spawn(700, 7, r"C:\Program Files\Git\cmd\git.exe", true);
        let mut attributor = attributor(&fake);
        let t0 = Instant::now();

        assert!(attributor.resolve_all([key(700, 7)], t0).is_empty());
        assert!(attributor.is_pending(&key(700, 7)));
        assert!(attributor.get(&key(700, 7)).is_none());

        fake.allow(700);
        assert!(
            attributor
                .resolve_all([key(700, 7)], t0 + Duration::from_millis(100))
                .is_empty(),
            "retries wait for the retry interval"
        );
        let created = attributor.resolve_all([key(700, 7)], t0 + AppAttributor::RETRY_INTERVAL);
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].exe_path, r"C:\Program Files\Git\cmd\git.exe");
        assert!(!attributor.is_pending(&key(700, 7)));
        let app = &attributor.get(&key(700, 7)).unwrap().app;
        assert_eq!(app.display_name, "git.exe");
        assert_eq!(app.pid, Some(700));
    }

    #[test]
    fn a_key_still_unreadable_after_the_retry_window_becomes_unknown() {
        let fake = Arc::new(FakeProcesses::default());
        fake.spawn(800, 8, r"C:\Windows\System32\protected.exe", true);
        fake.spawn(801, 8, r"C:\Windows\System32\other.exe", true);
        let mut attributor = attributor(&fake);
        let t0 = Instant::now();

        attributor.resolve_all([key(800, 8), key(801, 8)], t0);
        let created = attributor.resolve_all(
            [key(800, 8), key(801, 8)],
            t0 + AppAttributor::PENDING_LIMIT,
        );
        assert_eq!(created.len(), 1, "the shared identity is reported once");
        assert_eq!(created[0].id, UNKNOWN_PROCESS_ID);
        for pid in [800, 801] {
            let attribution = attributor.get(&key(pid, 8)).unwrap();
            assert_eq!(attribution.app.app_identity_id, UNKNOWN_PROCESS_ID);
            assert_eq!(attribution.app.display_name, UNKNOWN_PROCESS_NAME);
            assert_eq!(attribution.app.pid, Some(pid));
            assert!(!attributor.is_pending(&key(pid, 8)));
        }
    }

    #[test]
    fn a_process_that_exited_becomes_unknown_without_waiting() {
        let fake = Arc::new(FakeProcesses::default());
        fake.spawn(900, 9, r"C:\tools\curl.exe", true);
        let mut attributor = attributor(&fake);
        let t0 = Instant::now();

        attributor.resolve_all([key(900, 9)], t0);
        assert!(attributor.is_pending(&key(900, 9)));
        fake.exit(900);
        let created = attributor.resolve_all([key(900, 9)], t0 + AppAttributor::RETRY_INTERVAL);
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].id, UNKNOWN_PROCESS_ID);

        // A pid reused by a newer process: the original is gone too.
        fake.spawn(901, 2, r"C:\tools\new.exe", false);
        let created = attributor.resolve_all([key(901, 1)], t0);
        assert_eq!(created[0].id, UNKNOWN_PROCESS_ID);
        assert!(!attributor.is_pending(&key(901, 1)));
    }

    #[test]
    fn a_known_parent_is_named_in_the_display_but_not_the_identity() {
        let fake = Arc::new(FakeProcesses::default());
        fake.spawn(1_000, 10, r"C:\Program Files\Git\cmd\git.exe", false);
        fake.spawn(1_001, 11, r"C:\Program Files\Git\cmd\git.exe", false);
        fake.parents
            .lock()
            .unwrap()
            .insert(1_000, "powershell.exe".to_string());
        let mut attributor = attributor(&fake);
        let created = attributor.resolve_all([key(1_000, 10), key(1_001, 11)], Instant::now());

        let via = &attributor.get(&key(1_000, 10)).unwrap().app;
        assert_eq!(via.display_name, "git.exe via powershell.exe");
        assert_eq!(via.pid, Some(1_000));
        let plain = &attributor.get(&key(1_001, 11)).unwrap().app;
        assert_eq!(plain.display_name, "git.exe");
        assert_eq!(via.app_identity_id, plain.app_identity_id);
        assert!(created
            .iter()
            .all(|identity| identity.id == via.app_identity_id));
    }

    #[test]
    fn launcher_and_same_name_parents_are_not_named() {
        assert_eq!(
            with_parent("git.exe".into(), "cmd.exe"),
            "git.exe via cmd.exe"
        );
        assert_eq!(with_parent("code.exe".into(), "explorer.exe"), "code.exe");
        assert_eq!(with_parent("code.exe".into(), "Explorer.EXE"), "code.exe");
        assert_eq!(with_parent("chrome.exe".into(), "chrome.exe"), "chrome.exe");
        assert_eq!(with_parent("git.exe".into(), " "), "git.exe");
    }

    #[test]
    fn system_pseudo_processes_keep_their_fixed_names() {
        let fake = Arc::new(FakeProcesses::default());
        fake.spawn(4, 1, "", true);
        let mut attributor = attributor(&fake);
        let created = attributor.resolve_all([key(4, 1)], Instant::now());
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].exe_path, "System");
        assert_eq!(
            attributor.get(&key(4, 1)).unwrap().app.display_name,
            "System"
        );
        assert!(!attributor.is_pending(&key(4, 1)));
        assert!(attributor.get(&key(4, 1)).unwrap().app.system_process);
    }

    #[test]
    fn the_token_account_decides_system_process_with_the_path_as_fallback() {
        let fake = Arc::new(FakeProcesses::default());
        fake.spawn(100, 1, r"C:\Program Files\Agent\agent.exe", false);
        fake.spawn(104, 1, r"C:\Windows\System32\notepad.exe", false);
        fake.spawn(108, 1, r"C:\Windows\System32\svchost.exe", false);
        fake.spawn(112, 1, r"C:\Program Files\Tool\tool.exe", false);
        let mut tokens = fake.tokens.lock().unwrap();
        tokens.insert(100, "S-1-5-18".into());
        tokens.insert(104, "S-1-5-21-1-2-3-1001".into());
        drop(tokens);
        let mut attributor =
            attributor(&fake).with_system_rule(SystemProcessRule::new(Some(r"C:\Windows")));
        let keys = [key(100, 1), key(104, 1), key(108, 1), key(112, 1)];
        attributor.resolve_all(keys, Instant::now());
        let system: Vec<bool> = keys
            .iter()
            .map(|key| attributor.get(key).unwrap().app.system_process)
            .collect();
        assert_eq!(
            system,
            [true, false, true, false],
            "SYSTEM token, user token under the Windows folder, no token under it, no token elsewhere"
        );
    }
}
