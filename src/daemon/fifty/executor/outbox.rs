use super::*;
impl Executor {
    pub(in crate::daemon::fifty) fn retry_pending(&self, row: &Value) -> Result<()> {
        if !matches!(row["status"].as_str(), Some("prepared" | "submitted")) {
            return Ok(());
        }
        let id = text(&row["txid"])?;
        let Some(durable) = self.store.wallet_transaction(id)? else {
            return Ok(());
        };
        if !matches!(durable["status"].as_str(), Some("prepared" | "submitted")) {
            // A captured page can outlive closure cancellation or conflict
            // reconciliation. Its stale row never authorizes another send.
            return Ok(());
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
            return Ok(());
        }
        self.ensure_job_active(job_id)?;
        let payload = &row["payload"];
        if !self.store.fifty_payload_supported(payload) {
            crate::logging::event("unsupported_legacy_fifty_outbox_preserved");
            return Ok(());
        }
        ensure!(
            uint(&payload["fee_sompi"])? <= self.config.max_fee_sompi,
            "Fifty frozen fee exceeds current operator ceiling"
        );
        // Only accepted-chain ingestion confirms delivery. Unknown outcomes keep
        // their exact signatures and input reservations throughout retries.
        let mut current = row.clone();
        // A captured page may predate another successful submission. Preserve
        // that durable uncertainty when repairing the exact same intent.
        current["status"] = durable["status"].clone();
        if self.chain.is_in_mempool(payload).unwrap_or(false) {
            // Positive propagation evidence needs no further broadcast.
            self.ensure_job_active(job_id)?;
            if current["status"] == "prepared" {
                self.store.mark_wallet_transaction(id, "submitted")?;
            }
            return Ok(());
        }
        let current = self.prepare_fifty_retry(&current)?;
        let payload = &current["payload"];
        crate::wallet::operator::validate_prepared(payload)?;
        crate::wallet::operator::validate_inputs(&self.chain, payload)?;
        ensure!(!self.token.is_cancelled(), "Fifty shutdown requested");
        self.ensure_job_active(job_id)?;
        // All read-only validation precedes this durable broadcast boundary.
        // Closure during those RPCs can still expire a provably unsent intent;
        // an uncertain actual submit must retain its input reservations.
        self.store
            .mark_wallet_transaction(text(&current["txid"])?, "submitted")?;
        self.ensure_job_active(job_id)?;
        self.chain.submit(payload)?;
        Ok(())
    }
}
