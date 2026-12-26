//! DNS observers: systemd-resolved varlink monitor first, raw port-53
//! capture as fallback. DoH/DoT is invisible to both; endpoints without an
//! observed answer are labelled `HostSource::None` (or enrichment rDNS).

pub mod capture;
pub mod matcher;
pub mod resolved;
pub mod wire;

use std::sync::Mutex;

use async_trait::async_trait;
use tokio::sync::mpsc;

use crate::error::SourceError;
use crate::network::common::{DnsObservation, DnsObserver};

/// Starts the first candidate that succeeds.
pub struct FallbackDnsObserver {
    candidates: Vec<Box<dyn DnsObserver>>,
    active: Mutex<Option<usize>>,
    failures: Mutex<Vec<String>>,
}

impl FallbackDnsObserver {
    pub fn new(candidates: Vec<Box<dyn DnsObserver>>) -> Self {
        Self {
            candidates,
            active: Mutex::new(None),
            failures: Mutex::new(Vec::new()),
        }
    }

    pub fn active_name(&self) -> Option<String> {
        let index = (*self.active.lock().ok()?)?;
        Some(self.candidates[index].name().to_string())
    }

    pub fn failures(&self) -> Vec<String> {
        self.failures.lock().map(|f| f.clone()).unwrap_or_default()
    }
}

#[async_trait]
impl DnsObserver for FallbackDnsObserver {
    fn name(&self) -> &str {
        "network.dns"
    }

    async fn start(&self, observations: mpsc::Sender<DnsObservation>) -> Result<(), SourceError> {
        let mut failures = Vec::new();
        for (index, candidate) in self.candidates.iter().enumerate() {
            match candidate.start(observations.clone()).await {
                Ok(()) => {
                    if let Ok(mut active) = self.active.lock() {
                        *active = Some(index);
                    }
                    if let Ok(mut f) = self.failures.lock() {
                        *f = failures;
                    }
                    return Ok(());
                }
                Err(err) => failures.push(format!("{}: {err}", candidate.name())),
            }
        }
        let reason = if failures.is_empty() {
            "no DNS observer available".to_string()
        } else {
            failures.join("; ")
        };
        if let Ok(mut f) = self.failures.lock() {
            *f = failures;
        }
        Err(SourceError::Unavailable(reason))
    }

    async fn stop(&self) -> Result<(), SourceError> {
        let active = self.active.lock().ok().and_then(|mut a| a.take());
        match active {
            Some(index) => self.candidates[index].stop().await,
            None => Ok(()),
        }
    }
}
