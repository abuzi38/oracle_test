use super::*;
enum PendingOutcome {
    Deferred,
    Observed,
    Progress,
}
impl Executor {
    pub(in crate::daemon::fifty) fn retry_pending(&mut self, row: &Value) -> Result<bool> {
        let key = format!("pending:{}", text(&row["txid"])?);
        if self
            .cooldown
            .get(&key)
            .is_some_and(|until| *until > Instant::now())
        {
            return Ok(false);
        }
        // Reserve the retry window before any RPC. Failed checks and uncertain
        // sends must not be repeated on every accepted-chain pulse.
        self.cooldown.insert(
            key.clone(),
            Instant::now() + Duration::from_secs(self.config.poll_seconds.clamp(5, 60)),
        );
        let result = self.retry_pending_once(row);
        if matches!(&result, Ok(PendingOutcome::Deferred))
            || result.as_ref().is_err_and(|error| {
                error.is::<inputs::JobStopped>() || error.is::<inputs::ScanHealthPaused>()
            })
        {
            // A valid future lock is ordinary readiness, not a failed attempt.
            // The very next pulse may observe a now-final transaction.
            self.cooldown.remove(&key);
        }
        result.map(|outcome| matches!(outcome, PendingOutcome::Progress))
    }
    fn retry_pending_once(&mut self, row: &Value) -> Result<PendingOutcome> {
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
            return Ok(PendingOutcome::Deferred);
        }
        self.ensure_job_active(job_id)?;
        if !self.pending_clock_due(job_id)? {
            return Ok(PendingOutcome::Deferred);
        }
        let payload = &row["payload"];
        if !self.store.fifty_payload_supported(payload) {
            crate::logging::event("unsupported_legacy_fifty_outbox_preserved");
            return Ok(PendingOutcome::Deferred);
        }
        ensure!(
            uint(&payload["fee_sompi"])? <= self.config.max_fee_sompi,
            "Fifty frozen fee exceeds current operator ceiling"
        );
        if !self.chain.transaction_is_finalized(payload)? {
            return Ok(PendingOutcome::Deferred);
        }
        // Only accepted-chain ingestion confirms delivery. Unknown outcomes keep
        // their exact signatures and input reservations throughout retries.
        let mut current = row.clone();
        // A captured page may predate another successful submission. Preserve
        // that durable uncertainty when repairing the exact same intent.
        current["status"] = durable["status"].clone();
        if self.chain.is_in_mempool(payload)? {
            // Positive propagation evidence needs no further broadcast.
            self.ensure_job_active(job_id)?;
            if current["status"] == "prepared" {
                self.store.mark_wallet_transaction(id, "submitted")?;
                return Ok(PendingOutcome::Progress);
            }
            return Ok(PendingOutcome::Observed);
        }
        if !self.pending_clock_due(job_id)? {
            return Ok(PendingOutcome::Deferred);
        }
        let current = self.prepare_fifty_retry(&current)?;
        // A first-birth repair can change txid. The new frozen variant belongs
        // to this same attempt and must inherit its retry window even if the
        // following validation or submission fails.
        self.cooldown.insert(
            format!("pending:{}", text(&current["txid"])?),
            Instant::now() + Duration::from_secs(self.config.poll_seconds.clamp(5, 60)),
        );
        let payload = &current["payload"];
        crate::wallet::operator::validate_prepared(payload)?;
        crate::wallet::operator::validate_inputs(&self.chain, payload)?;
        ensure!(!self.token.is_cancelled(), "Fifty shutdown requested");
        self.ensure_job_active(job_id)?;
        if !self.pending_clock_due(job_id)? {
            self.cooldown
                .remove(&format!("pending:{}", text(&current["txid"])?));
            return Ok(PendingOutcome::Deferred);
        }
        // All read-only validation precedes this durable broadcast boundary.
        // Closure during those RPCs can still expire a provably unsent intent;
        // an uncertain actual submit must retain its input reservations.
        self.store
            .begin_fifty_submission(job_id, payload, || self.ensure_job_active(job_id))?;
        self.chain.submit(payload)?;
        Ok(PendingOutcome::Progress)
    }
    fn pending_clock_due(&self, id: &str) -> Result<bool> {
        let row = self
            .store
            .fifty_job(id)?
            .context("Fifty pending job disappeared")?;
        let job: ChainCell = serde_json::from_value(row["record"]["job"].clone())?;
        let adapter = crate::fifty::adapter_for_cell(&job)?;
        adapter.validate_job(&job)?;
        Ok(!adapter.uses_server_clock() || server_clock_due(&job)?)
    }
}
