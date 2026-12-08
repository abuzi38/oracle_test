//! Compact local terminal decisions survive restart and accepted-chain rewinds.
use super::*;

impl Store {
    /// A rejected source collection never becomes executable merely because its
    /// public job is advertised again. Keep one small marker, not response bodies.
    pub fn reject_fifty_job(&self, id: &str, node: &str, reason: &str) -> Result<()> {
        crate::config::hex32(&json!(id))?;
        crate::config::hex32(&json!(node))?;
        ensure!(
            reason == "no_valid_numeric_sources",
            "unsupported job rejection reason"
        );
        self.write(|| {
            if self.fifty_job_rejection(id, node)?.is_some() {
                return Ok(());
            }
            ensure!(self.fifty_job(id)?.is_some(), "unknown Fifty job");
            ensure!(
                self.fifty_observation(id, node)?.is_none(),
                "cannot reject a frozen answer"
            );
            self.db.execute(
                "INSERT OR IGNORE INTO fifty_job_rejections(job_id,node_key,reason) VALUES(?,?,?)",
                params![id, node, reason],
            )?;
            Ok(())
        })
    }

    pub fn fifty_job_rejection(&self, id: &str, node: &str) -> Result<Option<Value>> {
        let reason: Option<String> = self
            .db
            .query_row(
                "SELECT reason FROM fifty_job_rejections WHERE job_id=? AND node_key=?",
                params![id, node],
                |row| row.get(0),
            )
            .optional()?;
        Ok(reason.map(|reason| json!({"job_id":id,"node_key":node,"reason":reason})))
    }
    /// Retire public working data only after retained chain and financial users
    /// no longer need it. The small rejection marker prevents future recollection.
    pub(super) fn prune_rejected_fifty(&self) -> Result<()> {
        let candidates = self.rows(
            "SELECT h.job_id,h.record FROM fifty_heads h \
             JOIN fifty_job_rejections j ON j.job_id=h.job_id \
             WHERE NOT EXISTS(SELECT 1 FROM scan_history s WHERE s.anchor=h.anchor) \
             AND NOT EXISTS(SELECT 1 FROM fifty_events e JOIN scan_history s \
               ON s.anchor=e.anchor WHERE e.job_id=h.job_id) \
             AND NOT EXISTS(SELECT 1 FROM fifty_observations o WHERE o.job_id=h.job_id) \
             AND NOT EXISTS(SELECT 1 FROM fifty_receipts r JOIN wallet_transactions w \
               ON w.txid=r.txid WHERE r.job_id=h.job_id) \
             AND NOT EXISTS(SELECT 1 FROM fifty_admissions a JOIN wallet_transactions w \
               ON w.txid=a.txid WHERE a.job_id=h.job_id) \
             ORDER BY h.job_id LIMIT 64",
            [],
        )?;
        if candidates.is_empty() {
            return Ok(());
        }
        let reserved = self.reserved_inputs()?;
        for candidate in candidates {
            let id = field(&candidate, "job_id")?;
            let record: Value = serde_json::from_str(field(&candidate, "record")?)?;
            if reserved.contains(&point(&record["job"]["outpoint"])?) {
                continue;
            }
            self.db
                .execute("DELETE FROM fifty_events WHERE job_id=?", [id])?;
            self.db
                .execute("DELETE FROM fifty_heads WHERE job_id=?", [id])?;
        }
        Ok(())
    }
}
