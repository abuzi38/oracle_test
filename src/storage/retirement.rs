//! Forget terminal public results only after chain and financial pins expire.
use super::*;

impl Store {
    pub fn fifty_job_retired(&self, id: &str) -> Result<bool> {
        crate::config::hex32(&json!(id))?;
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM fifty_retired WHERE job_id=?1 OR genesis_txid=?1)",
            [id],
            |r| r.get(0),
        )?)
    }
    pub fn set_fifty_refund_owner(&self, node_key: &str) -> Result<()> {
        crate::config::hex32(&json!(node_key))?;
        self.write(|| self.set_meta("fifty_refund_owner", node_key))
    }
    pub(super) fn closed_financial_pin(&self, id: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM wallet_transactions w WHERE w.status IN ('prepared','submitted') \
             AND (EXISTS(SELECT 1 FROM fifty_receipts r WHERE r.txid=w.txid AND r.job_id=?1) \
             OR EXISTS(SELECT 1 FROM fifty_admissions a WHERE a.txid=w.txid AND a.job_id=?1)))",
            [id], |r| r.get(0),
        )?)
    }
    pub(super) fn retire_closed_fifty(&self) -> Result<()> {
        let sql = "SELECT * FROM (SELECT job_id,record,anchor,0 AS archived FROM fifty_heads h WHERE status='closed' AND anchor IS NOT NULL \
             AND NOT EXISTS(SELECT 1 FROM scan_history s WHERE s.anchor=h.anchor) \
             AND NOT EXISTS(SELECT 1 FROM fifty_events e JOIN scan_history s ON s.anchor=e.anchor WHERE e.job_id=h.job_id) \
             UNION ALL SELECT job_id,NULL AS record,anchor,1 AS archived FROM fifty_closed_archive h \
             WHERE NOT EXISTS(SELECT 1 FROM scan_history s WHERE s.anchor=h.anchor) \
             AND NOT EXISTS(SELECT 1 FROM fifty_events e JOIN scan_history s ON s.anchor=e.anchor WHERE e.job_id=h.job_id) \
             AND NOT EXISTS(SELECT 1 FROM fifty_heads f WHERE f.job_id=h.job_id)) c WHERE job_id>?1 \
             AND NOT EXISTS(SELECT 1 FROM fifty_retirement_quarantine q WHERE q.job_id=c.job_id) ORDER BY job_id LIMIT 64";
        let after = self.meta("fifty_retirement_after")?.unwrap_or_default();
        let mut candidates = self.rows(sql, [&after])?;
        if candidates.is_empty() && !after.is_empty() {
            candidates = self.rows(sql, [""])?;
        }
        if candidates.is_empty() {
            self.prune_refund_history()?;
            return Ok(());
        }
        let reserved = self.reserved_inputs()?;
        let last = candidates
            .last()
            .map(|r| field(r, "job_id").map(str::to_owned))
            .transpose()?;
        for row in candidates {
            let id = field(&row, "job_id")?;
            if self.closed_financial_pin(id)? {
                continue;
            }
            let prepared = (|| -> Result<(Value, String, i64)> {
                let record = if row["archived"] == 1 {
                    super::fifty_archive::lookup(&self.db, id)?
                        .context("legacy closed result missing")?["record"]
                        .clone()
                } else {
                    serde_json::from_str(field(&row, "record")?)?
                };
                let (txid, index) = point(&record["job"]["outpoint"])?;
                Ok((record, txid, index))
            })();
            let (record, txid, index) = match prepared {
                Ok(record) => record,
                Err(error) => {
                    self.quarantine_retirement(id, error)?;
                    continue;
                }
            };
            if reserved.contains(&(txid.clone(), index)) {
                continue;
            }
            let anchor = field(&row, "anchor")?;
            if let Err(error) = self.retain_local_refund_proof(id, anchor, &record) {
                self.quarantine_retirement(id, error)?;
                continue;
            }
            self.db.execute(
                "INSERT INTO fifty_retired VALUES(?,?,?,?,?) ON CONFLICT(job_id) DO NOTHING",
                params![id, record["genesis_txid"].as_str(), txid, index, anchor],
            )?;
            for table in [
                "fifty_events",
                "fifty_heads",
                "fifty_observations",
                "fifty_closed_archive",
            ] {
                self.db
                    .execute(&format!("DELETE FROM {table} WHERE job_id=?"), [id])?;
            }
        }
        if let Some(last) = last {
            self.set_meta("fifty_retirement_after", &last)?;
        }
        self.prune_refund_history()
    }
    fn quarantine_retirement(&self, id: &str, error: anyhow::Error) -> Result<()> {
        // SQLite failures are transactional failures, never bad-public-record
        // hints. Propagate them so the enclosing scan rolls back in full.
        if error.downcast_ref::<rusqlite::Error>().is_some() {
            return Err(error);
        }
        self.db.execute(
            "INSERT OR IGNORE INTO fifty_retirement_quarantine VALUES(?,'invalid_closed_evidence')",
            [id],
        )?;
        crate::logging::event("fifty_closed_evidence_quarantined_retirement_deferred");
        Ok(())
    }
    pub(super) fn retired_summary(&self) -> Result<Value> {
        // Every marker mutation advances the global epoch through schema triggers.
        // Recovery must not deserialize lifetime markers on each short DAG reorg.
        Ok(
            json!({"count":self.db.query_row("SELECT count(*) FROM fifty_retired",[],|r|r.get::<_,i64>(0))?,
            "refund_proofs":self.db.query_row("SELECT count(*) FROM fifty_refund_proofs",[],|r|r.get::<_,i64>(0))?,
            "refund_events":self.db.query_row("SELECT count(*) FROM fifty_refund_events",[],|r|r.get::<_,i64>(0))?}),
        )
    }
}

#[cfg(test)]
#[path = "retirement_tests.rs"]
mod retirement_tests;
