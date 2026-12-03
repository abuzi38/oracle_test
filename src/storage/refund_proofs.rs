//! Minimal local anchor evidence, independent of deleted public Job results.
use super::*;

pub(super) fn lookup(db: &Connection, id: &str) -> Result<Option<Value>> {
    crate::config::hex32(&json!(id))?;
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='fifty_refund_proofs')",
        [], |r| r.get(0),
    )?;
    if !exists {
        return Ok(None);
    }
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT job_id,proof FROM fifty_refund_proofs WHERE job_id=?1 OR genesis_txid=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    row.map(|(id, raw)| {
        let mut proof: Value = serde_json::from_str(&raw)?;
        proof["job_id"] = json!(id);
        Ok(proof)
    })
    .transpose()
}
impl Store {
    pub fn fifty_refund_proof(&self, id: &str) -> Result<Option<Value>> {
        Ok(lookup(&self.db, id)?.filter(|proof| {
            proof["anchor_spent"].is_null() && proof["refund_unresolved"].is_null()
        }))
    }
    pub fn read_fifty_refund_proof(path: &Path, id: &str) -> Result<Option<Value>> {
        let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(Duration::from_secs(10))?;
        Ok(lookup(&db, id)?.filter(|proof| {
            proof["anchor_spent"].is_null() && proof["refund_unresolved"].is_null()
        }))
    }
    pub(super) fn retain_local_refund_proof(
        &self,
        id: &str,
        anchor: &str,
        record: &Value,
    ) -> Result<()> {
        let Some(owner) = self.meta("fifty_refund_owner")? else {
            return Ok(());
        };
        if !record["anchor_spent"].is_null() {
            return Ok(());
        }
        let job: crate::fifty::ChainCell = serde_json::from_value(record["job"].clone())?;
        if job.state.get("walletOwner")
            != Some(&argent_runtime::ArtifactValue::Bytes(hex::decode(owner)?))
            || job.state.get("authorityKind") != Some(&argent_runtime::ArtifactValue::Int(0))
        {
            return Ok(());
        }
        self.store_refund_update(id, anchor, record)
    }
    pub(super) fn update_retired_refund(
        &self,
        id: &str,
        anchor: &str,
        record: &Value,
    ) -> Result<()> {
        let previous = lookup(&self.db, id)?;
        if record["refund_proof"] != true || previous.is_none() {
            return Ok(());
        }
        self.store_refund_update(id, anchor, record)?;
        if !record["refund_unresolved"].is_null()
            && previous.is_some_and(|p| p["refund_unresolved"].is_null())
        {
            crate::logging::event("fifty_refund_proof_quarantined_successor_unavailable");
        }
        Ok(())
    }
    fn store_refund_update(&self, id: &str, anchor: &str, record: &Value) -> Result<()> {
        let job: crate::fifty::ChainCell = serde_json::from_value(record["job"].clone())?;
        let origin: crate::fifty::Origin = serde_json::from_value(record["job_origin"].clone())?;
        let adapter = crate::fifty_v2::embedded()?;
        adapter.validate_job_origin(&job, &origin)?;
        ensure!(
            adapter.validate_job(&job)?.phase >= 3 && job.id()?.to_string() == id,
            "refund proof is not the same terminal Job"
        );
        let proof = json!({"job":job,"job_origin":origin,"anchor":anchor,
            "genesis_txid":record["genesis_txid"],"refund_proof":true,
            "anchor_spent":record["anchor_spent"],"refund_unresolved":record["refund_unresolved"]});
        let raw = canonical(&proof)?;
        let txid = job.outpoint.transaction_id.to_string();
        self.db.execute(
            "INSERT INTO fifty_refund_events(job_id,anchor,proof) VALUES(?,?,?)",
            params![id, anchor, raw],
        )?;
        self.db.execute(
            "INSERT INTO fifty_refund_proofs VALUES(?,?,?,?,?,?) ON CONFLICT(job_id) DO UPDATE SET \
             genesis_txid=excluded.genesis_txid,head_txid=excluded.head_txid,head_index=excluded.head_index,anchor=excluded.anchor,proof=excluded.proof",
            params![id,record["genesis_txid"].as_str(),txid,job.outpoint.index,anchor,raw],
        )?;
        Ok(())
    }
    pub(super) fn rewind_refund_proofs(&self, removed: &[String]) -> Result<()> {
        let mut ids = BTreeSet::new();
        for anchor in removed {
            for row in self.rows(
                "SELECT DISTINCT job_id FROM fifty_refund_events WHERE anchor=?",
                [anchor],
            )? {
                ids.insert(field(&row, "job_id")?.to_owned());
            }
            self.db
                .execute("DELETE FROM fifty_refund_events WHERE anchor=?", [anchor])?;
        }
        for id in ids {
            let prior: Option<(String,String)> = self.db.query_row(
                "SELECT anchor,proof FROM fifty_refund_events WHERE job_id=? ORDER BY sequence DESC LIMIT 1",
                [&id], |r| Ok((r.get(0)?,r.get(1)?)),
            ).optional()?;
            if let Some((anchor, raw)) = prior {
                let p: Value = serde_json::from_str(&raw)?;
                let (tx, index) = point(&p["job"]["outpoint"])?;
                self.db.execute("UPDATE fifty_refund_proofs SET head_txid=?,head_index=?,anchor=?,proof=? WHERE job_id=?",
                    params![tx,index,anchor,raw,id])?;
            } else {
                self.db
                    .execute("DELETE FROM fifty_refund_proofs WHERE job_id=?", [&id])?;
            }
        }
        Ok(())
    }
    pub(super) fn prune_refund_history(&self) -> Result<()> {
        self.db.execute("DELETE FROM fifty_refund_events WHERE anchor NOT IN(SELECT anchor FROM scan_history) \
            AND sequence NOT IN(SELECT max(sequence) FROM fifty_refund_events WHERE anchor NOT IN(SELECT anchor FROM scan_history) GROUP BY job_id)", [])?;
        let spent = self.rows("SELECT job_id,head_txid,head_index FROM fifty_refund_proofs \
            WHERE json_type(proof,'$.anchor_spent')='object' AND anchor NOT IN(SELECT anchor FROM scan_history)", [])?;
        if spent.is_empty() {
            return Ok(());
        }
        let reserved = self.reserved_inputs()?;
        for row in spent {
            let id = field(&row, "job_id")?;
            if self.closed_financial_pin(id)?
                || reserved.contains(&(
                    field(&row, "head_txid")?.to_owned(),
                    integer(&row["head_index"])?,
                ))
            {
                continue;
            }
            self.db
                .execute("DELETE FROM fifty_refund_events WHERE job_id=?", [id])?;
            self.db
                .execute("DELETE FROM fifty_refund_proofs WHERE job_id=?", [id])?;
        }
        Ok(())
    }
}
