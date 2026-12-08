//! Process -> [`AppIdentity`] / [`AppRef`] attribution (exe via
//! `/proc/<pid>/exe`, cgroup path, systemd unit). Observation only: the
//! identity is the key a future cgroup/nftables enforcement path would use.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use uplink_core::identity::{AppIdentity, ProcessKey};
use uplink_core::time::Timestamp;
use uplink_proto::network::AppRef;

use super::cgroup::{identity_unit, CgroupInfo, CgroupResolver};
use super::procfs::ProcFs;

/// Placeholder exe path when a process exited before it could be resolved.
pub const UNKNOWN_EXE: &str = "unknown";

/// First uid of a regular login account (`UID_MIN` in `login.defs`).
pub const FIRST_USER_UID: u32 = 1000;

/// Whether a process is a system process: its effective `uid` is below
/// [`FIRST_USER_UID`] (root included), or it is a kernel thread (a `comm`
/// but no `exe`). An exited process, with none of these, is not.
pub fn is_system_process(uid: Option<u32>, exe: Option<&str>, comm: Option<&str>) -> bool {
    let kernel_thread = exe.is_none() && comm.is_some();
    kernel_thread || uid.is_some_and(|uid| uid < FIRST_USER_UID)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedApp {
    pub identity: AppIdentity,
    pub app: AppRef,
    pub containerized: bool,
}

/// Builds the identity from already-read process facts (pure).
///
/// `AppIdentity::id` is derived from the exe path plus the *normalized*
/// unit ([`identity_unit`]) so transient scopes do not mint a new id per
/// launch; `systemd_unit` keeps the raw unit name. `uid` is the effective
/// uid, read for [`is_system_process`].
pub fn build_app(
    pid: u32,
    exe: Option<String>,
    comm: Option<String>,
    uid: Option<u32>,
    cgroup: Option<CgroupInfo>,
    seen_at: Timestamp,
) -> ResolvedApp {
    let system_process = is_system_process(uid, exe.as_deref(), comm.as_deref());
    let unit = cgroup.as_ref().and_then(|c| c.unit.clone());
    let exe_path = exe.clone().unwrap_or_else(|| match &comm {
        Some(comm) => format!("[{comm}]"),
        None => UNKNOWN_EXE.to_string(),
    });
    let mut identity = AppIdentity::new(exe_path.clone(), None, unit.clone(), seen_at);
    identity.id = AppIdentity::derive_id(
        &exe_path,
        None,
        unit.as_deref().and_then(identity_unit).as_deref(),
    );
    identity.cgroup_path = cgroup.as_ref().map(|c| c.path.clone());
    let display_name = exe
        .as_deref()
        .and_then(|e| Path::new(e).file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .or(comm)
        .or_else(|| unit.clone())
        .unwrap_or_else(|| UNKNOWN_EXE.to_string());
    ResolvedApp {
        app: AppRef {
            app_identity_id: identity.id.clone(),
            display_name,
            exe_path: exe,
            pid: Some(pid),
            services: Vec::new(),
            systemd_unit: unit,
            system_process,
        },
        containerized: cgroup.map(|c| c.containerized).unwrap_or(false),
        identity,
    }
}

/// Cached resolver shared by flow sources (warm on first sight, while the
/// process is still alive) and the engine.
#[derive(Debug)]
pub struct AppResolver {
    proc: ProcFs,
    cgroups: CgroupResolver,
    cache: HashMap<ProcessKey, ResolvedApp>,
    capacity: usize,
}

pub type SharedResolver = Arc<Mutex<AppResolver>>;

impl Default for AppResolver {
    fn default() -> Self {
        Self::new(ProcFs::default(), CgroupResolver::default())
    }
}

impl AppResolver {
    pub const DEFAULT_CAPACITY: usize = 8_192;

    pub fn new(proc: ProcFs, cgroups: CgroupResolver) -> Self {
        Self {
            proc,
            cgroups,
            cache: HashMap::new(),
            capacity: Self::DEFAULT_CAPACITY,
        }
    }

    pub fn shared(self) -> SharedResolver {
        Arc::new(Mutex::new(self))
    }

    /// Resolves (once) and returns the app for `key`. `cgroup_id` (from
    /// eBPF) is used when `/proc/<pid>/cgroup` is gone or unreadable.
    pub fn observe(&mut self, key: ProcessKey, cgroup_id: Option<u64>) -> &ResolvedApp {
        if !self.cache.contains_key(&key) {
            if self.cache.len() >= self.capacity {
                let proc = &self.proc;
                self.cache
                    .retain(|k, _| proc.process_key(k.pid).as_ref() == Some(k));
                if self.cache.len() >= self.capacity {
                    self.cache.clear();
                }
            }
            let resolved = self.resolve_uncached(key, cgroup_id);
            self.cache.insert(key, resolved);
        }
        &self.cache[&key]
    }

    fn resolve_uncached(&mut self, key: ProcessKey, cgroup_id: Option<u64>) -> ResolvedApp {
        // Only trust /proc/<pid> if it is still the same process instance.
        // `start_time_ticks == 0` marks a pid from another pid namespace or
        // an unresolvable exited process: /proc could name a stranger.
        let alive = key.start_time_ticks != 0 && self.proc.process_key(key.pid) == Some(key);
        let (exe, comm, uid, cgroup_path) = if alive {
            (
                self.proc.exe_path(key.pid),
                self.proc.comm(key.pid),
                self.proc.owner_uid(key.pid),
                self.proc.cgroup_path(key.pid),
            )
        } else {
            (None, None, None, None)
        };
        let cgroup_path = cgroup_path.or_else(|| cgroup_id.and_then(|id| self.cgroups.resolve(id)));
        build_app(
            key.pid,
            exe,
            comm,
            uid,
            cgroup_path.as_deref().map(CgroupInfo::from_path),
            uplink_core::time::now(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_accounts_and_kernel_threads_are_system_processes() {
        let exe = Some("/usr/bin/curl");
        assert!(is_system_process(Some(0), exe, Some("curl")), "root");
        assert!(is_system_process(Some(101), exe, None), "systemd-resolve");
        assert!(is_system_process(Some(999), exe, None));
        assert!(!is_system_process(Some(1000), exe, None), "first user");
        assert!(!is_system_process(Some(65_534), exe, None), "nobody");
        assert!(is_system_process(None, None, Some("kworker/0:1")));
        assert!(!is_system_process(None, None, None), "exited");
        assert!(!is_system_process(None, exe, Some("curl")), "uid unknown");
    }

    #[test]
    fn build_app_sets_the_system_process_flag() {
        let now = uplink_core::time::now();
        let curl = |uid| build_app(7, Some("/usr/bin/curl".into()), None, uid, None, now);
        assert!(!curl(Some(1000)).app.system_process);
        assert!(curl(Some(0)).app.system_process);
        let kthread = build_app(2, None, Some("kthreadd".into()), Some(0), None, now);
        assert_eq!(kthread.app.exe_path, None);
        assert!(kthread.app.system_process);
    }
}
