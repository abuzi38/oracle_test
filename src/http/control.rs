//! Operator resource budgets and cooperative cancellation shared by collection tasks.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct HttpLimits {
    pub concurrency: usize,
    pub dns_concurrency: usize,
    pub attempt_timeout_ms: u64,
    pub retry_backoff_ms: u64,
}
impl Default for HttpLimits {
    fn default() -> Self {
        Self {
            concurrency: 8,
            dns_concurrency: 8,
            attempt_timeout_ms: 30000,
            retry_backoff_ms: 100,
        }
    }
}
impl HttpLimits {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.concurrency > 0 && self.dns_concurrency > 0,
            "HTTP and DNS concurrency must be positive"
        );
        ensure!(
            self.attempt_timeout_ms > 0,
            "HTTP attempt timeout must be positive"
        );
        ensure!(
            Instant::now()
                .checked_add(Duration::from_millis(self.attempt_timeout_ms))
                .is_some(),
            "HTTP timeout overflow"
        );
        ensure!(
            Instant::now()
                .checked_add(Duration::from_millis(
                    self.retry_backoff_ms.saturating_mul(4)
                ))
                .is_some(),
            "HTTP retry delay overflow"
        );
        Ok(())
    }
}
#[derive(Clone, Default)]
pub struct Cancellation {
    cancelled: Arc<AtomicBool>,
    parents: Vec<Arc<AtomicBool>>,
}
impl Cancellation {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
            || self
                .parents
                .iter()
                .any(|parent| parent.load(Ordering::Acquire))
    }
    pub(crate) fn child(&self) -> Self {
        let mut parents = self.parents.clone();
        parents.push(self.cancelled.clone());
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            parents,
        }
    }
    pub(crate) fn wait(&self, delay: Duration, deadline: Instant) -> bool {
        let end = Instant::now()
            .checked_add(delay)
            .unwrap_or(deadline)
            .min(deadline);
        while !self.is_cancelled() && Instant::now() < end {
            std::thread::sleep(
                end.saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(20)),
            );
        }
        !self.is_cancelled() && Instant::now() < deadline
    }
}

#[cfg(test)]
mod cancellation_tests {
    use super::*;
    #[test]
    fn job_cancellation_isolated_while_shutdown_reaches_all_descendants() {
        let shutdown = Cancellation::default();
        let job = shutdown.child();
        let sibling = shutdown.child();
        let descendant = job.child();
        job.cancel();
        assert!(job.is_cancelled() && descendant.is_cancelled());
        assert!(!shutdown.is_cancelled() && !sibling.is_cancelled());
        shutdown.cancel();
        assert!(sibling.is_cancelled());
    }
    #[test]
    fn child_cancellation_interrupts_existing_retry_wait() {
        let shutdown = Cancellation::default();
        let job = shutdown.child();
        let waiting = job.clone();
        let started = Instant::now();
        let task = std::thread::spawn(move || {
            waiting.wait(
                Duration::from_secs(5),
                Instant::now() + Duration::from_secs(10),
            )
        });
        job.cancel();
        assert!(!task.join().unwrap());
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(!shutdown.is_cancelled());
    }
}
