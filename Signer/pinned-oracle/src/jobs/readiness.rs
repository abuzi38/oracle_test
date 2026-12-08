//! Live local readiness checks shared by scheduling and delivery.
use crate::{sources::http::Cancellation, storage::Store};
use anyhow::Result;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug)]
pub(crate) struct ScanHealthPaused;
impl std::fmt::Display for ScanHealthPaused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("accepted chain scan is not healthy; financial work deferred")
    }
}
impl std::error::Error for ScanHealthPaused {}
#[derive(Debug)]
pub(crate) struct JobStopped;
impl std::fmt::Display for JobStopped {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("accepted job is no longer ready; financial work stopped")
    }
}
impl std::error::Error for JobStopped {}

pub(crate) fn ensure_job_active(
    store: &Store,
    token: &Cancellation,
    healthy: &AtomicBool,
    id: &str,
) -> Result<()> {
    if token.is_cancelled() || store.fifty_job_execution_state(id)? != "ready" {
        return Err(JobStopped.into());
    }
    ensure_chain_healthy(healthy)
}
pub(crate) fn ensure_chain_healthy(healthy: &AtomicBool) -> Result<()> {
    if !healthy.load(Ordering::Acquire) {
        return Err(ScanHealthPaused.into());
    }
    Ok(())
}
