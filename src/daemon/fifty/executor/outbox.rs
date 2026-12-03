use super::*;
impl Executor {
    pub(super) fn retry_pending(&self, row: &Value) -> Result<()> {
        let payload = &row["payload"];
        if !self.store.fifty_payload_supported(payload) {
            crate::logging::event("unsupported_legacy_fifty_outbox_preserved");
            return Ok(());
        }
        let id = text(&row["txid"])?;
        ensure!(
            uint(&payload["fee_sompi"])? <= self.config.max_fee_sompi,
            "Fifty frozen fee exceeds current operator ceiling"
        );
        if row["job_id"]
            .as_str()
            .and_then(|id| self.store.fifty_job(id).ok().flatten())
            .is_none_or(|j| j["status"] == "unknown" || j["anchor"].is_null())
        {
            return Ok(());
        }
        // Only accepted-chain ingestion confirms delivery. Unknown outcomes keep
        // their exact signatures and input reservations throughout retries.
        let mut current = row.clone();
        if row["status"] == "prepared" {
            self.store.mark_wallet_transaction(id, "submitted")?;
            current["status"] = json!("submitted");
        }
        if !self.chain.is_in_mempool(payload).unwrap_or(false) {
            let current = self.prepare_fifty_retry(&current)?;
            let payload = &current["payload"];
            crate::wallet::operator::validate_prepared(payload)?;
            crate::wallet::operator::validate_inputs(&self.chain, payload)?;
            ensure!(!self.token.is_cancelled(), "Fifty shutdown requested");
            self.ensure_chain_healthy()?;
            self.chain.submit(payload)?;
        }
        Ok(())
    }
}
