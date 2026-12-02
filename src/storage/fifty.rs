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
            let count: i64 = self
                .db
                .query_row("SELECT count(*) FROM fifty_events", [], |r| r.get(0))?;
            ensure!(
                count + 1 + i64::from(baseline.is_some()) <= self.limits["max_reports"],
                "Fifty journal capacity reached; cursor retained; increase storage.max_reports or inspect retained reorg and financial evidence"
            );
            let head_count: i64 = self.db.query_row(
                "SELECT count(*) FROM fifty_heads WHERE status!='closed'",
                [],
                |r| r.get(0),
            )?;
            ensure!(
                status == "closed"
                    || head_count < self.limits["max_jobs"]
                    || self.fifty_job(id)?.is_some_and(|r| r["status"] != "closed"),
                "Fifty active job capacity reached; cursor retained; increase storage.max_jobs or resolve active jobs"
            );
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
        self.db.execute("DELETE FROM fifty_events WHERE anchor NOT IN(SELECT anchor FROM scan_history) AND sequence NOT IN(SELECT max(sequence) FROM fifty_events WHERE anchor NOT IN(SELECT anchor FROM scan_history) GROUP BY job_id)",[])?;
        self.archive_closed_fifty()?;
        Ok(())
    }
    pub(super) fn rewind_fifty(&self, removed: &[String]) -> Result<()> {
        let mut ids = BTreeSet::new();
        for anchor in removed {
            let conflicts =
                self.rows("SELECT txid FROM fifty_conflicts WHERE anchor=?", [anchor])?;
            self.db
                .execute("DELETE FROM fifty_conflicts WHERE anchor=?", [anchor])?;
            for conflict in conflicts {
                let txid = field(&conflict, "txid")?;
                self.db.execute("UPDATE wallet_transactions SET status='submitted' WHERE txid=? AND status='expired' AND NOT EXISTS(SELECT 1 FROM fifty_conflicts f WHERE f.txid=wallet_transactions.txid)",[txid])?;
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
            let job = self.fifty_job(id)?.context("unknown Fifty job")?;
            ensure!(job["status"] == "ready", "Fifty job head is not proven");
            let count: i64 =
                self.db
                    .query_row("SELECT count(*) FROM fifty_observations", [], |r| r.get(0))?;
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
                let rows = self.wallet_transactions(None)?;
                ensure!(
                    !rows
                        .iter()
                        .any(|r| r["txid"] == old["txid"] && r["status"] != "expired"),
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
        let mut rows=self.rows("SELECT w.*,coalesce((SELECT f.job_id FROM fifty_receipts f WHERE f.txid=w.txid),(SELECT f.job_id FROM fifty_admissions f WHERE f.txid=w.txid)) AS job_id FROM wallet_transactions w WHERE EXISTS(SELECT 1 FROM fifty_receipts a WHERE a.txid=w.txid) OR EXISTS(SELECT 1 FROM fifty_admissions a WHERE a.txid=w.txid) ORDER BY w.txid",[])?;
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
        let transactions = self.fifty_transactions()?;
        let has_cells: bool =
            self.db
                .query_row("SELECT EXISTS(SELECT 1 FROM fifty_cells)", [], |r| r.get(0))?;
        if transactions.is_empty() && !has_cells {
            return Ok(());
        }
        let pending: Vec<_> = transactions
            .iter()
            .filter(|r| r["status"] == "prepared" || r["status"] == "submitted")
            .collect();
        let payloads: BTreeMap<_, _> = transactions
            .iter()
            .map(|r| Ok((field(r, "txid")?.to_owned(), r["payload"].clone())))
            .collect::<Result<_>>()?;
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
            let Some(payload) = payloads.get(txid) else {
                continue;
            };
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
                let count: i64 =
                    self.db
                        .query_row("SELECT count(*) FROM fifty_cells", [], |r| r.get(0))?;
                ensure!(
                    count < self.limits["max_wallet_cells"],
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
mod tests {
    use super::*;
    fn ready(store: &Store, head: &str, anchor: &str) -> Result<()> {
        store.apply_fifty_updates(&[json!({"job_id":"11".repeat(32),"anchor":anchor,"status":"ready","record":{"job":{"outpoint":{"transactionId":head,"index":0}}}})])
    }
    #[test]
    fn frozen_choice_and_reorg() -> Result<()> {
        let s = Store::open(Path::new(":memory:"), None)?;
        let id = "11".repeat(32);
        let key = "22".repeat(32);
        let first = "33".repeat(32);
        let second = "44".repeat(32);
        ready(&s, &first, &first)?;
        let original = json!({"selected_source_index":0,"selected_value":"42"});
        assert_eq!(s.save_fifty_observation(&id, &key, &original)?, original);
        assert_eq!(
            s.save_fifty_observation(&id, &key, &json!({"selected_source_index":1}))?,
            original
        );
        ready(&s, &second, &second)?;
        s.rewind_fifty(&[second])?;
        assert_eq!(
            s.fifty_job(&id)?.unwrap()["record"]["job"]["outpoint"]["transactionId"],
            first
        );
        s.rewind_fifty(&[first])?;
        assert_eq!(s.fifty_job(&id)?.unwrap()["status"], "unknown");
        assert_eq!(s.fifty_observation(&id, &key)?, Some(original));
        Ok(())
    }
    #[test]
    fn accepted_competitor_releases_only_until_its_reorg() -> Result<()> {
        let s = Store::open(Path::new(":memory:"), None)?;
        let id = "11".repeat(32);
        let node = "22".repeat(32);
        let head = "33".repeat(32);
        ready(&s, &head, &head)?;
        s.save_fifty_observation(&id, &node, &json!({"selected_value":"42"}))?;
        let point = json!({"transactionId":head,"index":0});
        let signed = json!({"txid":"44".repeat(32),"inputs":[point]});
        s.prepare_fifty_admission(&id, &node, &point, &signed)?;
        assert_eq!(s.reserved_inputs()?.len(), 1);
        // Missing RPC or mempool evidence never calls this accepted-only path.
        let competitor = json!({"txid":"55".repeat(32),"accepting_block":"66".repeat(32),"transaction":{"inputs":[{"previousOutpoint":point}]}});
        s.apply_fifty_cells(&[competitor])?;
        assert_eq!(s.fifty_transactions()?[0]["status"], "expired");
        assert!(s.reserved_inputs()?.is_empty());
        s.rewind_fifty(&["66".repeat(32)])?;
        assert_eq!(s.fifty_transactions()?[0]["status"], "submitted");
        assert_eq!(s.reserved_inputs()?.len(), 1);
        assert_eq!(
            s.fifty_observation(&id, &node)?.unwrap()["selected_value"],
            "42"
        );
        Ok(())
    }
    #[test]
    fn head_compare_and_shared_reservation() -> Result<()> {
        let s = Store::open(Path::new(":memory:"), None)?;
        let id = "11".repeat(32);
        let node = "22".repeat(32);
        let head = "33".repeat(32);
        ready(&s, &head, &head)?;
        s.save_fifty_observation(&id, &node, &json!({"selected_value":"42"}))?;
        let point = json!({"transactionId":head,"index":0});
        let payload = json!({"txid":"44".repeat(32),"inputs":[point]});
        assert!(s.prepare_fifty_admission(&id, &node, &point, &payload)?);
        assert!(!s.prepare_fifty_admission(&id, &node, &point, &payload)?);
        assert!(
            s.save_wallet_transaction(
                &json!({"txid":"55".repeat(32),"inputs":[point]}),
                "prepared"
            )
            .is_err()
        );
        assert!(
            s.prepare_fifty_admission(
                &id,
                &node,
                &json!({"transactionId":"66".repeat(32),"index":0}),
                &payload
            )
            .is_err()
        );
        Ok(())
    }
}
