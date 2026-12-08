use super::DeliveryContext;
use crate::delivery::diagnostics::*;
use crate::{
    jobs::{
        readiness::{JobStopped, ScanHealthPaused},
        timing::server_clock_due,
    },
    operations::config::{text, uint},
    transactions::fifty::ChainCell,
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
enum PendingOutcome {
    Deferred,
    Observed,
    Progress,
}
impl DeliveryContext<'_> {
    pub(crate) fn retry_pending_observed(
        &self,
        row: &Value,
        cooldown: &mut BTreeMap<String, Instant>,
        observer: &dyn DeliveryObserver,
    ) -> Result<bool> {
        let mut observation = Advisory::for_row(observer, row);
        let key = format!("pending:{}", text(&row["txid"])?);
        if cooldown
            .get(&key)
            .is_some_and(|until| *until > Instant::now())
        {
            observation.defer(
                Reason::RetryScheduled,
                NextAction::RetryAfter,
                WaitEvidence::Due,
                cooldown.get(&key).copied(),
            );
            return Ok(false);
        }
        // Reserve the retry window before any RPC. Failed checks and uncertain
        // sends must not be repeated on every accepted-chain pulse.
        cooldown.insert(
            key.clone(),
            Instant::now() + Duration::from_secs(self.policy.poll_seconds.clamp(5, 60)),
        );
        observation.enter(Phase::CheckLocal);
        let result = self.retry_pending_once(row, cooldown, &mut observation);
        if let Err(error) = &result {
            observation.failed(error);
        }
        if matches!(&result, Ok(PendingOutcome::Deferred))
            || result
                .as_ref()
                .is_err_and(|error| error.is::<JobStopped>() || error.is::<ScanHealthPaused>())
        {
            // A valid future lock is ordinary readiness, not a failed attempt.
            // The very next pulse may observe a now-final transaction.
            cooldown.remove(&key);
        }
        result.map(|outcome| matches!(outcome, PendingOutcome::Progress))
    }
    fn retry_pending_once(
        &self,
        row: &Value,
        cooldown: &mut BTreeMap<String, Instant>,
        observation: &mut Advisory<'_>,
    ) -> Result<PendingOutcome> {
        if !matches!(row["status"].as_str(), Some("prepared" | "submitted")) {
            return Ok(PendingOutcome::Deferred);
        }
        let id = text(&row["txid"])?;
        let Some(durable) = self.store.wallet_transaction(id)? else {
            return Ok(PendingOutcome::Deferred);
        };
        if !matches!(durable["status"].as_str(), Some("prepared" | "submitted")) {
            // A captured page can outlive closure cancellation or conflict
            // reconciliation. Its stale row never authorizes another send.
            return Ok(PendingOutcome::Deferred);
        }
        ensure!(
            durable["payload"] == row["payload"],
            "Fifty frozen intent changed"
        );
        let job_id = text(&row["job_id"])?;
        let state = self.store.fifty_job_execution_state(job_id)?;
        if state != "ready" {
            // Closure only permits ordinary financial reconciliation. Never
            // rebuild, sign or resend a frozen intent for a closed/missing job.
            if matches!(state, "closed" | "missing") {
                self.store.stop_fifty_job(job_id)?;
            }
            observation.defer(
                Reason::JobStopped,
                NextAction::NoNewSpend,
                WaitEvidence::Due,
                None,
            );
            return Ok(PendingOutcome::Deferred);
        }
        self.ensure_job_active(job_id)?;
        if !self.pending_clock_due(job_id, observation)? {
            return Ok(PendingOutcome::Deferred);
        }
        let payload = &row["payload"];
        if !self.store.fifty_payload_supported(payload) {
            observation.defer(
                Reason::UnsupportedHistory,
                NextAction::NoNewSpend,
                WaitEvidence::Due,
                None,
            );
            crate::logging::event("unsupported_legacy_fifty_outbox_preserved");
            return Ok(PendingOutcome::Deferred);
        }
        ensure!(
            uint(&payload["fee_sompi"])? <= self.policy.max_fee_sompi,
            "Fifty frozen fee exceeds current operator ceiling"
        );
        observation.enter(Phase::CheckFinality);
        if !self.chain.transaction_is_finalized(payload)? {
            let lock = &payload["transaction"]["lockTime"];
            let evidence = lock
                .as_u64()
                .or_else(|| lock.as_str()?.parse().ok())
                .map_or(WaitEvidence::Due, |lock_time| {
                    WaitEvidence::NativeFinality { lock_time }
                });
            observation.defer(
                Reason::TransactionNotFinal,
                NextAction::AwaitChainEvidence,
                evidence,
                None,
            );
            return Ok(PendingOutcome::Deferred);
        }
        observation.gate_due(ProtocolGate::NativeFinality);
        // Only accepted-chain ingestion confirms delivery. Unknown outcomes keep
        // their exact signatures and input reservations throughout retries.
        let mut current = row.clone();
        // A captured page may predate another successful submission. Preserve
        // that durable uncertainty when repairing the exact same intent.
        current["status"] = durable["status"].clone();
        observation.enter(Phase::CheckMempool);
        if self.chain.is_in_mempool(payload)? {
            observation.defer(
                Reason::MempoolObserved,
                NextAction::AwaitChainEvidence,
                WaitEvidence::Due,
                None,
            );
            // Positive propagation evidence needs no further broadcast.
            self.ensure_job_active(job_id)?;
            if current["status"] == "prepared" {
                self.store.mark_wallet_transaction(id, "submitted")?;
                return Ok(PendingOutcome::Progress);
            }
            return Ok(PendingOutcome::Observed);
        }
        if !self.pending_clock_due(job_id, observation)? {
            return Ok(PendingOutcome::Deferred);
        }
        let current = self.prepare_fifty_retry_once(&current, observation)?;
        observation.tx(&current["payload"]);
        // A first-birth repair can change txid. The new frozen variant belongs
        // to this same attempt and must inherit its retry window even if the
        // following validation or submission fails.
        cooldown.insert(
            format!("pending:{}", text(&current["txid"])?),
            Instant::now() + Duration::from_secs(self.policy.poll_seconds.clamp(5, 60)),
        );
        let payload = &current["payload"];
        crate::wallet::operator::validate_prepared(payload)?;
        observation.enter(Phase::ValidateInputs);
        crate::wallet::operator::validate_inputs(self.chain, payload)?;
        ensure!(!self.token.is_cancelled(), "Fifty shutdown requested");
        self.ensure_job_active(job_id)?;
        if !self.pending_clock_due(job_id, observation)? {
            cooldown.remove(&format!("pending:{}", text(&current["txid"])?));
            return Ok(PendingOutcome::Deferred);
        }
        // All read-only validation precedes this durable broadcast boundary.
        // Closure during those RPCs can still expire a provably unsent intent;
        // an uncertain actual submit must retain its input reservations.
        observation.enter(Phase::CommitIntent);
        let changed = self
            .store
            .begin_fifty_submission_changed(job_id, payload, || self.ensure_job_active(job_id))?;
        if changed {
            observation.durable(DurableMilestone::SubmissionStarted);
        }
        observation.enter(Phase::Submit);
        self.chain.submit(payload)?;
        Ok(PendingOutcome::Progress)
    }
    fn pending_clock_due(&self, id: &str, observation: &Advisory<'_>) -> Result<bool> {
        let row = self
            .store
            .fifty_job(id)?
            .context("Fifty pending job disappeared")?;
        let job: ChainCell = serde_json::from_value(row["record"]["job"].clone())?;
        let adapter = crate::fifty::adapter_for_cell(&job)?;
        adapter.validate_job(&job)?;
        let due = !adapter.uses_server_clock() || server_clock_due(&job)?;
        if due {
            observation.gate_due(ProtocolGate::ProfileClock);
        } else {
            let query = match job.state.get("queryAt") {
                Some(argent_runtime::ArtifactValue::Int(value)) => u64::try_from(*value).ok(),
                _ => None,
            };
            let evidence = query.map_or(WaitEvidence::Due, |query_at_ms| {
                WaitEvidence::ProfileClock { query_at_ms }
            });
            observation.defer(
                Reason::ClockNotDue,
                NextAction::AwaitProfileClock,
                evidence,
                None,
            );
        }
        Ok(due)
    }
}
