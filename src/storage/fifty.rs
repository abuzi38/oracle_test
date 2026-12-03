//! Accepted-chain Fifty heads and immutable, shared-reservation admission outbox.
use super::*;
impl Store {
    /// A retry must identify an authentic current-profile job, never just carry
    /// a mutable profile label. Unknown legacy bytes remain reserved evidence.
    pub fn fifty_payload_supported(&self, payload: &Value) -> bool {
        crate::wallet::operator::fifty_payload_supported(payload)
    }
    pub fn read_fifty_head(path: &Path, id: &str) -> Result<Option<Value>> {
        crate::config::hex32(&json!(id))?;
        let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(Duration::from_secs(10))?;
        super::fifty_archive::lookup(&db, id)
    }
    pub fn fifty_head(&self, id: &str) -> Result<Option<Value>> {
        self.fifty_job(id)
    }
    pub fn fifty_jobs(&self) -> Result<Vec<Value>> {
        let mut rows = self.rows(
            "SELECT job_id,record,status,anchor FROM fifty_heads ORDER BY job_id",
            [],
        )?;
        for row in &mut rows {
            row["record"] = serde_json::from_str(field(row, "record")?)?;
        }
        Ok(rows)
    }
    pub fn fifty_job(&self, id: &str) -> Result<Option<Value>> {
        crate::config::hex32(&json!(id))?;
        super::fifty_archive::lookup(&self.db, id)
    }
    pub(super) fn apply_fifty_updates(&self, updates: &[Value]) -> Result<()> {
        for update in updates {
            let id = crate::config::hex32(&update["job_id"])?;
            if self.fifty_job_retired(id)? {
                if update["record"]["refund_proof"] == true {
                    ensure!(update["status"] == "closed", "retired Job cannot reopen");
                    self.update_retired_refund(id, field(update, "anchor")?, &update["record"])?;
                }
                continue;
            }
            let retired: bool = self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM fifty_job_rejections WHERE job_id=?1) \
                 AND NOT EXISTS(SELECT 1 FROM fifty_heads WHERE job_id=?1)",
                [id],
                |row| row.get(0),
            )?;
            if retired {
                continue;
            }
            let anchor = crate::config::hex32(&update["anchor"])?;
            let status = field(update, "status")?;
            ensure!(
                ["ready", "unknown", "closed"].contains(&status),
                "invalid Fifty head status"
            );
            let raw = canonical(&update["record"])?;
            ensure!(
                raw.len() as i64 <= self.limits["max_report_bytes"],
                "Fifty head exceeds capacity"
            );
            let baseline = if !self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM fifty_heads WHERE job_id=?)",
                [id],
                |r| r.get::<_, bool>(0),
            )? {
                super::fifty_archive::lookup(&self.db, id)?
            } else {
                None
            };
            let count: i64 = if self.limits["max_reports"] == i64::MAX {
                0
            } else {
                self.db
                    .query_row("SELECT count(*) FROM fifty_events", [], |r| r.get(0))?
            };
            ensure!(
                count + 1 + i64::from(baseline.is_some()) <= self.limits["max_reports"],
                "Fifty journal capacity reached; cursor retained; increase storage.max_reports or inspect retained reorg and financial evidence"
            );
            if status != "closed" && self.limits["max_jobs"] != i64::MAX {
                let already_active: bool = self.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM fifty_heads WHERE job_id=? AND status!='closed')",
                    [id],
                    |r| r.get(0),
                )?;
                if !already_active {
                    let count: i64 = self.db.query_row(
                        "SELECT count(*) FROM fifty_heads WHERE status!='closed'",
                        [],
                        |r| r.get(0),
                    )?;
                    ensure!(
                        count < self.limits["max_jobs"],
                        "Fifty active job capacity reached; cursor retained; increase storage.max_jobs or resolve active jobs"
                    );
                }
            }
            // If an archived terminal head is inspected, preserve its baseline
            // until the new acceptance suffix leaves the recovery window.
            if let Some(old) = baseline {
                self.db.execute(
                    "INSERT INTO fifty_events(job_id,anchor,record,status) VALUES(?,?,?,'closed')",
                    params![id, field(&old, "anchor")?, canonical(&old["record"])?],
                )?;
            }
            self.db
                .execute("DELETE FROM fifty_closed_archive WHERE job_id=?", [id])?;
            self.db.execute(
                "INSERT INTO fifty_events(job_id,anchor,record,status) VALUES(?,?,?,?)",
                params![id, anchor, raw, status],
            )?;
            self.db.execute("INSERT INTO fifty_heads VALUES(?,?,?,?) ON CONFLICT(job_id) DO UPDATE SET record=excluded.record,status=excluded.status,anchor=excluded.anchor",params![id,raw,status,anchor])?;
        }
        Ok(())
    }
    pub(super) fn prune_fifty_history(&self) -> Result<()> {
        self.db.execute("DELETE FROM fifty_cells WHERE spent_anchor IS NOT NULL AND spent_anchor NOT IN(SELECT anchor FROM scan_history)",[])?;
        self.db.execute(concat!(
"DELETE FROM fifty_events WHERE anchor NOT IN(SELECT anchor FROM scan_history) AND sequence NOT IN(SELECT ",
"max(sequence) FROM fifty_events WHERE anchor NOT IN(SELECT anchor FROM scan_history) GROUP BY job_id)"
),[])?;
        self.prune_rejected_fifty()?;
        self.retire_closed_fifty()?;
        Ok(())
    }
    pub(super) fn rewind_fifty(&self, removed: &[String]) -> Result<()> {
        self.rewind_refund_proofs(removed)?;
        let mut ids = BTreeSet::new();
        for anchor in removed {
            let conflicts =
                self.rows("SELECT txid FROM fifty_conflicts WHERE anchor=?", [anchor])?;
            self.db
                .execute("DELETE FROM fifty_conflicts WHERE anchor=?", [anchor])?;
            for conflict in conflicts {
                let txid = field(&conflict, "txid")?;
                self.db.execute(concat!(
"UPDATE wallet_transactions SET status='submitted' WHERE txid=? AND status='expired' AND NOT EXISTS(SELECT 1 ",
"FROM fifty_conflicts f WHERE f.txid=wallet_transactions.txid)"
),[txid])?;
            }
            self.db
                .execute("DELETE FROM fifty_cells WHERE anchor=?", [anchor])?;
            self.db.execute(
                "UPDATE fifty_cells SET spent_anchor=NULL WHERE spent_anchor=?",
                [anchor],
            )?;
        }
        for anchor in removed {
            for row in self.rows(
                "SELECT DISTINCT job_id FROM fifty_events WHERE anchor=?",
                [anchor],
            )? {
                ids.insert(field(&row, "job_id")?.to_owned());
            }
            self.db
                .execute("DELETE FROM fifty_events WHERE anchor=?", [anchor])?;
        }
        for id in ids {
            let previous=self.rows("SELECT record,status,anchor FROM fifty_events WHERE job_id=? ORDER BY sequence DESC LIMIT 1",[&id])?;
            if let Some(p) = previous.first() {
                self.db.execute(
                    "UPDATE fifty_heads SET record=?,status=?,anchor=? WHERE job_id=?",
                    params![
                        field(p, "record")?,
                        field(p, "status")?,
                        field(p, "anchor")?,
                        id
                    ],
                )?;
            } else {
                // Keep identity and collected observation, but never authorize work without origin.
                self.db.execute(
                    "UPDATE fifty_heads SET status='unknown',anchor=NULL WHERE job_id=?",
                    [&id],
                )?;
            }
        }
        Ok(())
    }
    /// Freeze both the random source choice and its original observations once.
    pub fn save_fifty_observation(
        &self,
        id: &str,
        node: &str,
        observation: &Value,
    ) -> Result<Value> {
        crate::config::hex32(&json!(id))?;
        crate::config::hex32(&json!(node))?;
        let raw = canonical(observation)?;
        ensure!(
            raw.len() as i64 <= self.limits["max_report_bytes"],
            "Fifty observation exceeds capacity"
        );
        self.write(|| {
            self.fifty_job(id)?.context("unknown Fifty job")?;
            ensure!(
                self.fifty_job_rejection(id, node)?.is_none(),
                "job source collection is terminal"
            );
            // A completed observation may outlive its accepted head during a
            // reorg. Freezing it authorizes no spend; signing still checks ready.
            let count: i64 = if self.limits["max_reports"] == i64::MAX {
                0
            } else {
                self.db
                    .query_row("SELECT count(*) FROM fifty_observations", [], |r| r.get(0))?
            };
            ensure!(
                count < self.limits["max_reports"] || self.fifty_observation(id, node)?.is_some(),
                "Fifty observation capacity reached"
            );
            self.db.execute(
                "INSERT OR IGNORE INTO fifty_observations VALUES(?,?,?)",
                params![id, node, raw],
            )?;
            self.fifty_observation(id, node)?
                .context("Fifty observation commit missing")
        })
    }
    pub fn fifty_observation(&self, id: &str, node: &str) -> Result<Option<Value>> {
        let raw: Option<String> = self
            .db
            .query_row(
                "SELECT observation FROM fifty_observations WHERE job_id=? AND node_key=?",
                params![id, node],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(raw) = raw {
            return Ok(Some(serde_json::from_str(&raw)?));
        }
        Ok(self
            .fifty_job(id)?
            .and_then(|head| head["record"]["local_observations"].get(node).cloned()))
    }
    /// The signed transaction shares reservations with wallet payments and old reports.
    /// Head comparison and persistence occur under one SQLite write transaction.
    pub fn prepare_fifty_admission(
        &self,
        id: &str,
        node: &str,
        expected_head: &Value,
        payload: &Value,
    ) -> Result<bool> {
        crate::config::hex32(&json!(node))?;
        self.write(|| {
            let job = self.fifty_job(id)?.context("unknown Fifty job")?;
            ensure!(
                job["status"] == "ready" && job["record"]["job"]["outpoint"] == *expected_head,
                "Fifty head changed; rebuild from frozen observation"
            );
            ensure!(
                self.fifty_observation(id, node)?.is_some(),
                "source choice must be durable before signing"
            );
            let txid = crate::config::hex32(&payload["txid"])?;
            let existing = self.rows(
                "SELECT txid FROM fifty_admissions WHERE job_id=? AND node_key=?",
                params![id, node],
            )?;
            for old in existing {
                if old["txid"] == txid {
                    return Ok(false);
                }
                let prior = self.wallet_transaction(field(&old, "txid")?)?;
                ensure!(
                    !prior.is_some_and(|row| row["status"] != "expired"),
                    "previous admission remains reserved until accepted competitor proof"
                );
            }
            let inserted = self.save_wallet_transaction(payload, "prepared")?;
            self.db.execute(
                "INSERT INTO fifty_admissions VALUES(?,?,?)",
                params![id, node, txid],
            )?;
            Ok(inserted)
        })
    }
    pub fn prepare_fifty_activation(
        &self,
        id: &str,
        node: &str,
        head: &Value,
        payload: &Value,
    ) -> Result<bool> {
        self.write(|| {
            let job = self.fifty_job(id)?.context("unknown Fifty job")?;
            ensure!(
                job["status"] == "ready" && job["record"]["job"]["outpoint"] == *head,
                "Fifty activation origin unavailable"
            );
            let txid = crate::config::hex32(&payload["txid"])?;
            let inserted = self.save_wallet_transaction(payload, "prepared")?;
            // All executor operations share recovery/accepted-cell tracking.
            self.db.execute(
                "INSERT OR IGNORE INTO fifty_receipts VALUES(?,?,?)",
                params![id, node, txid],
            )?;
            Ok(inserted)
        })
    }
    pub fn prepare_fifty_receipt(
        &self,
        id: &str,
        node: &str,
        head: &Value,
        payload: &Value,
    ) -> Result<bool> {
        self.write(|| {
            let job = self.fifty_job(id)?.context("unknown Fifty job")?;
            ensure!(
                job["status"] == "ready" && job["record"]["job"]["outpoint"] == *head,
                "Fifty head changed before receipt commit"
            );
            ensure!(
                self.fifty_observation(id, node)?.is_some(),
                "source choice must be durable before receipt signing"
            );
            let txid = crate::config::hex32(&payload["txid"])?;
            let inserted = self.save_wallet_transaction(payload, "prepared")?;
            self.db.execute(
                "INSERT OR IGNORE INTO fifty_receipts VALUES(?,?,?)",
                params![id, node, txid],
            )?;
            Ok(inserted)
        })
    }
    pub fn fifty_transactions(&self) -> Result<Vec<Value>> {
        self.fifty_transaction_rows(false)
    }
    pub fn fifty_pending_transactions(&self) -> Result<Vec<Value>> {
        self.fifty_transaction_rows(true)
    }
    fn fifty_transaction_rows(&self, pending: bool) -> Result<Vec<Value>> {
        let status = if pending {
            "w.status IN ('prepared','submitted') AND "
        } else {
            ""
        };
        let mut rows = self.rows(
            &format!(
                "SELECT w.*, coalesce(r.job_id,a.job_id) AS job_id FROM wallet_transactions w \
             LEFT JOIN fifty_receipts r ON r.txid=w.txid \
             LEFT JOIN fifty_admissions a ON a.txid=w.txid \
             WHERE {status}(r.txid IS NOT NULL OR a.txid IS NOT NULL) ORDER BY w.txid"
            ),
            [],
        )?;
        for row in &mut rows {
            row["payload"] = serde_json::from_str(field(row, "payload")?)?;
        }
        Ok(rows)
    }
    pub fn fifty_cells(&self) -> Result<Vec<Value>> {
        let rows = self.rows(
            "SELECT cell FROM fifty_cells WHERE spent_anchor IS NULL ORDER BY txid,output_index",
            [],
        )?;
        rows.into_iter()
            .map(|r| Ok(serde_json::from_str(field(&r, "cell")?)?))
            .collect()
    }
    pub(super) fn apply_fifty_cells(&self, events: &[Value]) -> Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        let relevant: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM fifty_cells) OR \
             EXISTS(SELECT 1 FROM fifty_receipts) OR EXISTS(SELECT 1 FROM fifty_admissions)",
            [],
            |row| row.get(0),
        )?;
        if !relevant {
            return Ok(());
        }
        let pending = self.fifty_pending_transactions()?;
        for event in events {
            let txid = crate::config::hex32(&event["txid"])?;
            let anchor = crate::config::hex32(&event["accepting_block"])?;
            for input in event["transaction"]["inputs"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let (t, i) = point(&input["previousOutpoint"])?;
                for row in &pending {
                    if row["txid"] == txid {
                        continue;
                    }
                    if row["payload"]["inputs"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|p| point(p).is_ok_and(|p| p == (t.clone(), i)))
                    {
                        let invalid = field(row, "txid")?;
                        self.db.execute(
                            "INSERT OR IGNORE INTO fifty_conflicts VALUES(?,?)",
                            params![invalid, anchor],
                        )?;
                        self.db.execute(
                            "UPDATE wallet_transactions SET status='expired' WHERE txid=?",
                            [invalid],
                        )?;
                    }
                }
                self.db.execute(
                    "UPDATE fifty_cells SET spent_anchor=? WHERE txid=? AND output_index=?",
                    params![anchor, t, i],
                )?;
            }
            // Match accepted IDs directly, including confirmed/expired intents
            // replayed after a reorg, without decoding unrelated history.
            let raw: Option<String> = self
                .db
                .query_row(
                    "SELECT payload FROM wallet_transactions w WHERE w.txid=?1 AND \
                 (EXISTS(SELECT 1 FROM fifty_receipts WHERE txid=?1) OR \
                  EXISTS(SELECT 1 FROM fifty_admissions WHERE txid=?1))",
                    [txid],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(raw) = raw else {
                continue;
            };
            let payload: Value = serde_json::from_str(&raw)?;
            if payload["next_states"].is_null() {
                continue;
            }
            let tx: kaspa_consensus_core::tx::Transaction =
                crate::chain::rpc::to_native_transaction(&event["transaction"])?.try_into()?;
            let next: Vec<(u32, String, crate::fifty::State)> =
                serde_json::from_value(payload["next_states"].clone())?;
            for (index, actor, state) in next {
                let cell = crate::fifty::ChainCell::from_tx(&tx, index, 0, actor, state)?;
                if crate::fifty::adapter_for_cell(&cell).is_err() {
                    // Historical unsupported cells remain immutable evidence, never active inputs.
                    continue;
                }
                let raw = canonical(&serde_json::to_value(cell)?)?;
                let count: i64 = if self.limits["max_wallet_cells"] == i64::MAX {
                    0
                } else {
                    self.db
                        .query_row("SELECT count(*) FROM fifty_cells", [], |r| r.get(0))?
                };
                ensure!(
                    count < self.limits["max_wallet_cells"]
                        || self.db.query_row(
                            "SELECT EXISTS(SELECT 1 FROM fifty_cells WHERE txid=? AND output_index=?)",
                            params![txid, index], |row| row.get::<_, bool>(0),
                        )?,
                    "Fifty cell archive capacity reached"
                );
                self.db.execute(
                    "INSERT OR IGNORE INTO fifty_cells VALUES(?,?,?,?,NULL)",
                    params![txid, index, raw, anchor],
                )?;
            }
        }
        // Spend history outside the retained reorganization suffix is final.
        Ok(())
    }
    pub fn fifty_admissions(&self) -> Result<Vec<Value>> {
        self.rows("SELECT a.job_id,a.node_key,a.txid,w.status FROM fifty_admissions a JOIN wallet_transactions w USING(txid) ORDER BY a.job_id,a.node_key,a.txid",[])
    }
}
#[cfg(test)]
#[path = "fifty_tests.rs"]
mod tests;
