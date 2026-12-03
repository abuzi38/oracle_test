//! Closed jobs leave no active records or permanent identity markers.
use super::*;

impl Store {
    /// A current execution hint, never a durable blacklist. Closed state exists
    /// only while its accepting event is inside the supported reorg journal.
    pub fn fifty_job_execution_state(&self, id: &str) -> Result<&'static str> {
        crate::config::hex32(&json!(id))?;
        let status: Option<String> = self.db.query_row(
            "SELECT status FROM fifty_heads WHERE job_id=?1 OR json_extract(record,'$.genesis_txid')=?1",
            [id], |r|r.get(0),
        ).optional()?;
        if let Some(status) = status {
            return Ok(if status == "ready" {
                "ready"
            } else if status == "closed" {
                "closed"
            } else {
                "unknown"
            });
        }
        let status: Option<String> = self
            .db
            .query_row(
                "SELECT status FROM fifty_events WHERE job_id=?1 ORDER BY sequence DESC LIMIT 1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        if status.as_deref() == Some("closed") {
            return Ok("closed");
        }
        let status: Option<String> = self.db.query_row(
            "SELECT status FROM fifty_events WHERE json_extract(record,'$.genesis_txid')=?1 ORDER BY sequence DESC LIMIT 1",
            [id],|r|r.get(0),
        ).optional()?;
        Ok(if status.as_deref() == Some("closed") {
            "closed"
        } else {
            "missing"
        })
    }
    pub(super) fn delete_closed_job(&self, id: &str) -> Result<()> {
        self.stop_fifty_job(id)?;
        for table in ["fifty_heads", "fifty_observations", "fifty_job_rejections"] {
            self.db
                .execute(&format!("DELETE FROM {table} WHERE job_id=?"), [id])?;
        }
        Ok(())
    }
    /// Cancel only intents that have never entered the submission path. Signed
    /// bytes and financial links remain available for independent reconciliation.
    pub fn stop_fifty_job(&self, id: &str) -> Result<usize> {
        crate::config::hex32(&json!(id))?;
        self.write(|| {
            let rows=self.rows("SELECT txid FROM wallet_transactions w WHERE status='prepared'
                AND (EXISTS(SELECT 1 FROM fifty_receipts r WHERE r.txid=w.txid AND r.job_id=?1)
                OR EXISTS(SELECT 1 FROM fifty_admissions a WHERE a.txid=w.txid AND a.job_id=?1))
                AND NOT EXISTS(SELECT 1 FROM wallet_deliveries d WHERE d.txid=w.txid AND d.status<>'prepared')",[id])?;
            for row in &rows {
                let txid=field(row,"txid")?;
                self.db.execute("INSERT INTO wallet_deliveries(txid,status,reason) VALUES(?,'prepared','fifty_job_stopped_unsent')
                    ON CONFLICT(txid) DO UPDATE SET reason='fifty_job_stopped_unsent' WHERE status='prepared'",[txid])?;
                self.db.execute("UPDATE wallet_transactions SET status='expired' WHERE txid=? AND status='prepared'",[txid])?;
            }
            Ok(rows.len())
        })
    }

    pub(super) fn freeze_open_reorg_observations(&self, id: &str) -> Result<()> {
        let prior = self.rows("SELECT sequence,record,status FROM fifty_events WHERE job_id=? AND status!='closed' ORDER BY sequence DESC LIMIT 1",[id])?;
        let Some(prior) = prior.first().filter(|r| r["status"] != "closed") else {
            return Ok(());
        };
        let observations = self.rows(
            "SELECT node_key,observation FROM fifty_observations WHERE job_id=?",
            [id],
        )?;
        let rejections = self.rows(
            "SELECT node_key,reason FROM fifty_job_rejections WHERE job_id=?",
            [id],
        )?;
        if observations.is_empty() && rejections.is_empty() {
            return Ok(());
        }
        let mut record: Value = serde_json::from_str(field(prior, "record")?)?;
        for observation in observations {
            record["rollback_observations"][field(&observation, "node_key")?] =
                serde_json::from_str(field(&observation, "observation")?)?;
        }
        for rejection in rejections {
            record["rollback_rejections"][field(&rejection, "node_key")?] =
                rejection["reason"].clone();
        }
        self.db.execute(
            "UPDATE fifty_events SET record=? WHERE sequence=?",
            params![canonical(&record)?, integer(&prior["sequence"])?],
        )?;
        Ok(())
    }
    pub(super) fn restore_open_reorg_head(&self, id: &str, prior: &Value) -> Result<()> {
        let mut record: Value = serde_json::from_str(field(prior, "record")?)?;
        self.restore_fifty_reorg_decisions(id, &mut record)?;
        self.db.execute("INSERT INTO fifty_heads VALUES(?,?,?,?) ON CONFLICT(job_id) DO UPDATE SET record=excluded.record,status=excluded.status,anchor=excluded.anchor",
            params![id,canonical(&record)?,field(prior,"status")?,prior["anchor"].as_str()])?;
        Ok(())
    }
    fn restore_fifty_reorg_decisions(&self, id: &str, record: &mut Value) -> Result<()> {
        if let Some(observations) = record
            .as_object_mut()
            .and_then(|r| r.remove("rollback_observations"))
        {
            for (node, observation) in observations
                .as_object()
                .context("rollback observations must be object")?
            {
                self.db.execute(
                    "INSERT OR IGNORE INTO fifty_observations VALUES(?,?,?)",
                    params![id, node, canonical(observation)?],
                )?;
            }
        }
        if let Some(rejections) = record
            .as_object_mut()
            .and_then(|r| r.remove("rollback_rejections"))
        {
            for (node, reason) in rejections
                .as_object()
                .context("rollback rejections must be object")?
            {
                ensure!(
                    reason == "no_valid_numeric_sources",
                    "invalid rollback rejection"
                );
                self.db.execute(
                    "INSERT OR IGNORE INTO fifty_job_rejections VALUES(?,?,?)",
                    params![id, node, reason.as_str()],
                )?;
            }
        }
        Ok(())
    }
    pub(super) fn rewind_fifty_heads(&self, removed: &[String]) -> Result<()> {
        let mut ids = BTreeSet::new();
        let mut open = BTreeMap::new();
        // Capture the frozen local decision before its open event can disappear
        // with the closure. A surviving earlier baseline may not contain it.
        for anchor in removed {
            for row in self.rows(
                "SELECT job_id,record,status,anchor FROM fifty_events WHERE anchor=? ORDER BY sequence DESC",
                [anchor],
            )? {
                let id = field(&row, "job_id")?.to_owned();
                ids.insert(id.clone());
                if row["status"] != "closed" {
                    open.entry(id).or_insert(row);
                }
            }
        }
        for anchor in removed {
            self.db
                .execute("DELETE FROM fifty_events WHERE anchor=?", [anchor])?;
        }
        for id in ids {
            let previous = self.rows(
                "SELECT record,status,anchor FROM fifty_events WHERE job_id=? ORDER BY sequence DESC LIMIT 1",
                [&id],
            )?;
            if let Some(prior) = previous.first() {
                if prior["status"] == "closed" {
                    self.delete_closed_job(&id)?;
                    continue;
                }
                self.restore_open_reorg_head(&id, prior)?;
                if let Some(removed_open) = open.get(&id) {
                    let mut record = serde_json::from_str(field(removed_open, "record")?)?;
                    self.restore_fifty_reorg_decisions(&id, &mut record)?;
                }
            } else if let Some(mut prior) = open.remove(&id) {
                // The old origin is no longer accepted. Preserve the local
                // choice but require rediscovery before authorizing any work.
                prior["status"] = json!("unknown");
                prior["anchor"] = Value::Null;
                self.restore_open_reorg_head(&id, &prior)?;
            } else {
                self.db.execute(
                    "UPDATE fifty_heads SET status='unknown',anchor=NULL WHERE job_id=?",
                    [&id],
                )?;
            }
        }
        Ok(())
    }
    pub(super) fn remove_legacy_closed_jobs(&self) -> Result<()> {
        for row in self.rows("SELECT job_id FROM fifty_heads WHERE status='closed'", [])? {
            let id = field(&row, "job_id")?;
            self.freeze_open_reorg_observations(id)?;
            self.delete_closed_job(id)?;
        }
        self.db.execute(
            "UPDATE fifty_events SET record=CASE WHEN json_valid(record)
            THEN json_object('genesis_txid',json_extract(record,'$.genesis_txid')) ELSE '{}' END
            WHERE status='closed' AND record<>CASE WHEN json_valid(record)
            THEN json_object('genesis_txid',json_extract(record,'$.genesis_txid')) ELSE '{}' END",
            [],
        )?;
        self.purge_closed_history()
    }
    pub(super) fn purge_closed_history(&self) -> Result<()> {
        // Unlike active jobs, closed jobs do not retain an eternal baseline.
        // Their previous open state is needed only until closure can no longer
        // be rolled back within the retained accepted-chain suffix.
        self.db.execute("DELETE FROM fifty_events WHERE job_id IN (
            SELECT e.job_id FROM fifty_events e WHERE e.status='closed'
            AND e.sequence=(SELECT max(p.sequence) FROM fifty_events p WHERE p.job_id=e.job_id)
            AND NOT EXISTS(SELECT 1 FROM fifty_events p JOIN scan_history s ON s.anchor=p.anchor WHERE p.job_id=e.job_id))",[])?;
        Ok(())
    }
}
