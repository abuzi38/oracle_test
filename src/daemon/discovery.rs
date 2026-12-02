//! Atomic accepted-chain ingestion and verified reorganization recovery.
use super::*;
impl Daemon {
    pub fn discover(&mut self, time: u64) -> Result<usize> {
        self.discovery_healthy = false;
        self.discovery_more = false;
        let result = self.ingest(time);
        if let Err(error) = &result {
            // Authorization/reward/wallet checks may reject a body after the
            // chain scan succeeded. No rejected candidate may poison retries.
            self.chain.discard_scan_cache();
            if error.is::<crate::chain::ScanViewChanged>() {
                // A fresh reorg proof can disappear while RPC reads complete.
                // Nothing was committed: let the next turn read the new view.
                self.discovery_more = true;
                crate::logging::event("discovery_view_changed");
                return Ok(0);
            }
        }
        result
    }
    fn ingest(&mut self, time: u64) -> Result<usize> {
        // One authoritative chain delta per turn. A reorganization is a normal
        // state transition: rewind once, then read the replacement branch on
        // the next turn. No nested scan/retry loop can starve other work.
        let cursor = self.store.get_cursor().context("discovery phase: commit")?;
        let scan = match self.chain.scan_events(cursor.as_deref()) {
            Ok(scan) => scan,
            Err(error) => {
                if let Some(reorg) = error.downcast_ref::<Reorganization>() {
                    let reorg = reorg.clone();
                    self.cancel_round_work();
                    self.recover_reorg(&reorg)
                        .context("discovery phase: reorganization")?;
                    self.discovery_more = true;
                    crate::logging::event("discovery_reorganization_applied");
                    return Ok(0);
                }
                return Err(error.context("discovery phase: accepted_chain"));
            }
        };
        let mut jobs = vec![];
        for event in &scan.events {
            if event["transaction"]["payload"]
                .as_str()
                .is_some_and(|s| s.starts_with("4f4a4f4202"))
            {
                match self.chain.validate_job(event) {
                    Ok(record) => {
                        let t = &record["manifest"]["time"];
                        let deadline = t["deadline"].as_u64().unwrap_or(uint(&t["step"])?.min(120));
                        if time <= uint(&t["end"])? + deadline {
                            jobs.push(record)
                        }
                    }
                    Err(error)
                        if error
                            .downcast_ref::<crate::chain::RetryableJobValidation>()
                            .is_some() =>
                    {
                        return Err(error.context("discovery phase: job_validation"));
                    }
                    Err(_) => crate::logging::event("invalid_job_skipped"),
                }
            }
        }
        let fifty_updates = self
            .chain
            .fifty_updates(&self.store, &scan.events)
            .context("discovery phase: fifty_tracking")?;
        let reward_spends = self
            .chain
            .reward_spends(&self.store, &scan.events)
            .context("discovery phase: reward_tracking")?;
        let reward_updates = self
            .chain
            .reward_updates(&self.store, &scan.events, &jobs)
            .context("discovery phase: reward_tracking")?;
        let deltas = if let Some(w) = &self.wallet_state {
            w.deltas(&self.chain, &self.store, &scan.events)
                .context("discovery phase: wallet_delta")?
        } else {
            json!({"upserts":[],"spent":[],"hints":[],"local_effect":false})
        };
        let before = uint(&self.store.counts().context("discovery phase: commit")?["jobs"])?;
        let accepted: Vec<_> = scan.events.iter().map(|e| e["txid"].clone()).collect();
        self.store.apply_scan(&json!({"cursor":scan.cursor,"jobs":jobs,"fifty_updates":fifty_updates,"fifty_events":scan.events,"reward_updates":reward_updates,"reward_spends":reward_spends,"wallet_upserts":deltas["upserts"],"wallet_spent":deltas["spent"],"accepted_txids":accepted,"scan_anchors":scan.anchors,"scan_anchor_details":scan.details,"local_effect":deltas["local_effect"],"wallet_hints":deltas["hints"],"now":time})).context("discovery phase: commit")?;
        let after = uint(&self.store.counts().context("discovery phase: commit")?["jobs"])?;
        self.discovery_more = scan.more;
        self.discovery_healthy = true;
        Ok(after.saturating_sub(before) as usize)
    }
    pub fn recover_reorg(&self, r: &Reorganization) -> Result<()> {
        if self
            .store
            .recover_reorg(&r.cursor, &r.removed, &r.ancestor)
            .is_ok()
        {
            return Ok(());
        }
        let snapshot = self.store.recovery_snapshot()?;
        let candidates = self.store.wallet_candidates()?;
        let verified = if let Some(w) = &self.wallet_state {
            w.revalidate(&self.chain, &candidates)?
        } else {
            ensure!(
                candidates.is_empty(),
                "wallet proof unavailable for reorganization"
            );
            vec![]
        };
        let mut unconfirmed = vec![];
        for table in ["reports", "wallet_transactions"] {
            for row in snapshot[table]
                .as_array()
                .context("recovery rows missing")?
            {
                if row["status"] == "confirmed" {
                    let payload = if row["payload"].is_string() {
                        serde_json::from_str(text(&row["payload"])?)?
                    } else {
                        row["payload"].clone()
                    };
                    if !self.chain.is_confirmed(&payload)?
                        && self.chain.reorg_unconfirmed(&payload)?
                    {
                        unconfirmed.push(text(&payload["txid"])?.into());
                    }
                }
            }
        }
        let fresh = self.chain.validate_reorg(r)?;
        self.store.recover_reorg_verified(
            &fresh.cursor,
            &fresh.removed,
            &fresh.ancestor,
            &snapshot,
            &verified,
            &unconfirmed,
        )?;
        Ok(())
    }
}
