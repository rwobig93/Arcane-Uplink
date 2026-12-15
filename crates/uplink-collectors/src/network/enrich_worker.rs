//! Background enrichment for the network pumps: the pump hands new remote
//! IPs to a worker task and drains finished batches from its own `select!`,
//! so slow reverse-DNS lookups never hold up flow ingestion or the live
//! flush.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use uplink_proto::reachability::HopEnrichment;

use crate::service::Enricher;

/// One finished request: `results[i]` belongs to `ips[i]`.
#[derive(Debug)]
pub struct EnrichedBatch {
    pub ips: Vec<IpAddr>,
    pub results: Vec<HopEnrichment>,
    /// How long the enricher took for this batch.
    pub elapsed: Duration,
}

pub struct EnrichmentWorker {
    requests: mpsc::Sender<Vec<IpAddr>>,
    finished: mpsc::Receiver<EnrichedBatch>,
    task: JoinHandle<()>,
}

impl EnrichmentWorker {
    /// Batches queued behind the one being enriched.
    const QUEUE: usize = 8;

    pub fn spawn(enricher: Arc<dyn Enricher>) -> Self {
        let (requests, mut queued) = mpsc::channel::<Vec<IpAddr>>(Self::QUEUE);
        let (done, finished) = mpsc::channel(Self::QUEUE);
        let task = tokio::spawn(async move {
            while let Some(ips) = queued.recv().await {
                let started = Instant::now();
                // Local answers (geo/ASN) go out before the slow lookups so
                // rows written meanwhile already carry them.
                if let Some(results) = enricher.enrich_local(&ips) {
                    let batch = EnrichedBatch {
                        ips: ips.clone(),
                        results,
                        elapsed: started.elapsed(),
                    };
                    if done.send(batch).await.is_err() {
                        break;
                    }
                }
                let started = Instant::now();
                let results = enricher.enrich(&ips).await;
                let elapsed = started.elapsed();
                let batch = EnrichedBatch {
                    ips,
                    results,
                    elapsed,
                };
                if done.send(batch).await.is_err() {
                    break;
                }
            }
        });
        Self {
            requests,
            finished,
            task,
        }
    }

    /// Queues `ips` without waiting; the batch comes back when the queue is
    /// full (or the worker is gone) so the caller can offer it again later.
    pub fn submit(&self, ips: Vec<IpAddr>) -> Result<(), Vec<IpAddr>> {
        self.requests.try_send(ips).map_err(|err| match err {
            mpsc::error::TrySendError::Full(ips) | mpsc::error::TrySendError::Closed(ips) => ips,
        })
    }

    /// The next finished batch; `None` only if the worker task died.
    pub async fn recv(&mut self) -> Option<EnrichedBatch> {
        self.finished.recv().await
    }
}

impl Drop for EnrichmentWorker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use tokio::sync::Notify;

    use super::*;

    struct Gated {
        gate: Notify,
    }

    #[async_trait]
    impl Enricher for Gated {
        async fn enrich(&self, ips: &[IpAddr]) -> Vec<HopEnrichment> {
            self.gate.notified().await;
            ips.iter()
                .map(|ip| HopEnrichment {
                    rdns: Some(format!("host-{ip}")),
                    ..HopEnrichment::default()
                })
                .collect()
        }
    }

    struct GatedWithLocal(Gated);

    #[async_trait]
    impl Enricher for GatedWithLocal {
        async fn enrich(&self, ips: &[IpAddr]) -> Vec<HopEnrichment> {
            self.0.enrich(ips).await
        }

        fn enrich_local(&self, ips: &[IpAddr]) -> Option<Vec<HopEnrichment>> {
            Some(
                ips.iter()
                    .map(|_| HopEnrichment {
                        country: Some("DE".into()),
                        ..HopEnrichment::default()
                    })
                    .collect(),
            )
        }
    }

    #[tokio::test]
    async fn local_results_arrive_before_the_slow_lookups() {
        let enricher = Arc::new(GatedWithLocal(Gated {
            gate: Notify::new(),
        }));
        let mut worker = EnrichmentWorker::spawn(enricher.clone());
        assert!(worker.submit(vec![ip(1)]).is_ok());
        let first = tokio::time::timeout(Duration::from_secs(5), worker.recv())
            .await
            .expect("local batch must not wait for the gate")
            .expect("batch");
        assert_eq!(first.results[0].country.as_deref(), Some("DE"));
        assert_eq!(first.results[0].rdns, None);
        enricher.0.gate.notify_one();
        let second = worker.recv().await.expect("batch");
        assert_eq!(second.results[0].rdns.as_deref(), Some("host-203.0.113.1"));
    }

    fn ip(last: u8) -> IpAddr {
        IpAddr::from([203, 0, 113, last])
    }

    #[tokio::test]
    async fn submitting_never_waits_for_the_enricher() {
        let enricher = Arc::new(Gated {
            gate: Notify::new(),
        });
        let mut worker = EnrichmentWorker::spawn(enricher.clone());
        assert!(worker.submit(vec![ip(1)]).is_ok());
        assert!(
            tokio::time::timeout(Duration::from_millis(50), worker.recv())
                .await
                .is_err(),
            "nothing finishes while the enricher blocks"
        );
        enricher.gate.notify_one();
        let batch = worker.recv().await.expect("batch");
        assert_eq!(batch.ips, vec![ip(1)]);
        assert_eq!(batch.results[0].rdns.as_deref(), Some("host-203.0.113.1"));
    }

    #[tokio::test]
    async fn a_full_queue_hands_the_batch_back() {
        let enricher = Arc::new(Gated {
            gate: Notify::new(),
        });
        let worker = EnrichmentWorker::spawn(enricher);
        let mut handed_back = None;
        for i in 0..=u8::try_from(EnrichmentWorker::QUEUE + 2).unwrap() {
            if let Err(ips) = worker.submit(vec![ip(i)]) {
                handed_back = Some((i, ips));
                break;
            }
        }
        let (i, ips) = handed_back.expect("queue must fill while the enricher blocks");
        assert_eq!(ips, vec![ip(i)]);
    }
}
