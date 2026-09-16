//! [`ProcessKey`] -> [`AppRef`] + [`AppIdentity`] attribution. Runs off the
//! event path (on a blocking thread from the pump): image path, hosted
//! services, optional cached Authenticode signer, and the process start time
//! as `first_seen`.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use uplink_core::identity::{AppIdentity, ProcessKey};
use uplink_core::time::{self as core_time, Timestamp};
use uplink_proto::network::AppRef;

use super::process::{ProcessInfoProvider, Win32ProcessInfo};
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

pub struct AppAttributor {
    processes: Box<dyn ProcessInfoProvider>,
    load_services: ServiceLoader,
    verify_signer: Option<SignerVerifier>,
    signers: SignerCache,
    services: ServiceMap,
    services_loaded_at: Option<Instant>,
    by_process: HashMap<ProcessKey, Attribution>,
}

impl AppAttributor {
    pub const SERVICE_REFRESH: Duration = Duration::from_secs(30);
    /// Faster refresh when a PID has no services (it may be a new service).
    pub const SERVICE_MISS_REFRESH: Duration = Duration::from_secs(5);
    pub const MAX_PROCESSES: usize = 16_384;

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
        }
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

    pub fn get(&self, key: &ProcessKey) -> Option<&Attribution> {
        self.by_process.get(key)
    }

    /// Attributes every key not seen before; returns their identities (to
    /// upsert). A PID reused by a new process has a different key and is
    /// attributed afresh.
    pub fn resolve_all(
        &mut self,
        keys: impl IntoIterator<Item = ProcessKey>,
        now: Instant,
    ) -> Vec<AppIdentity> {
        let mut created = Vec::new();
        for key in keys {
            if self.by_process.contains_key(&key) {
                continue;
            }
            if self.by_process.len() >= Self::MAX_PROCESSES {
                self.by_process.clear();
            }
            let attribution = self.attribute(key, now);
            created.push(attribution.identity.clone());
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

    fn attribute(&mut self, key: ProcessKey, now: Instant) -> Attribution {
        self.refresh_services(key.pid, now);
        let image = self.processes.image_path(key.pid);
        let services = self.services.services(key.pid).to_vec();
        let windows_service = self.services.identity_service(key.pid);
        let exe_path = match (&image, services.is_empty()) {
            (Some(path), _) => path.clone(),
            // Service host whose image is inaccessible: identity comes from
            // the service name alone, stable across restarts.
            (None, false) => String::new(),
            (None, true) => fallback_exe_path(key.pid),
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
        let app = AppRef {
            app_identity_id: identity.id.clone(),
            display_name: display_name(&services, image.as_deref(), key.pid),
            exe_path: image,
            pid: Some(key.pid),
            services,
            systemd_unit: None,
        };
        Attribution { app, identity }
    }
}

/// Placeholder executable path when neither image nor service is known.
pub fn fallback_exe_path(pid: u32) -> String {
    match pid {
        0 => "System Idle Process".to_string(),
        4 => "System".to_string(),
        _ => format!("unresolved:pid={pid}"),
    }
}

/// App reference for a key that has not been attributed (yet).
pub fn unresolved_app_ref(key: &ProcessKey) -> AppRef {
    let exe_path = fallback_exe_path(key.pid);
    AppRef {
        app_identity_id: AppIdentity::derive_id(&exe_path, None, None),
        display_name: exe_path,
        exe_path: None,
        pid: Some(key.pid),
        services: Vec::new(),
        systemd_unit: None,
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
    fallback_exe_path(pid)
}

/// FILETIME ticks (process creation time) -> [`Timestamp`]; `None` for 0.
pub fn filetime_to_timestamp(ticks: u64) -> Option<Timestamp> {
    if ticks == 0 {
        return None;
    }
    let nanos = (i128::from(ticks) - 116_444_736_000_000_000) * 100;
    Timestamp::from_unix_timestamp_nanos(nanos).ok()
}
