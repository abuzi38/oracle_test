use super::*;
impl Store {
    pub fn check_report_capacity(&self) -> Result<()> {
        self.capacity("reports", "max_reports", None, "")
    }
    pub fn save_job(
        &self,
        id: &str,
        manifest: &Value,
        txid: &str,
        anchor: Option<&str>,
    ) -> Result<bool> {
        text(id, "job id")?;
        text(txid, "discovered transaction")?;
        if let Some(a) = anchor {
            text(a, "job anchor")?;
        }
        crate::protocol::validate(manifest)?;
        let raw = canonical(manifest)?;
        self.write(|| {
            let old = self.rows("SELECT * FROM jobs WHERE job_id=?", [id])?;
            if old.is_empty() {
                self.capacity("jobs", "max_jobs", None, "")?;
            }
            let changed = self.db.execute(
                "INSERT OR IGNORE INTO jobs(job_id,manifest,discovered_txid,discovered_anchor,snapshot_cursor) VALUES(?,?,?,?,?)",
                params![id, raw, txid, anchor, anchor],
            )?;
            let row = &self.rows("SELECT * FROM jobs WHERE job_id=?", [id])?[0];
            ensure!(row["manifest"] == raw && row["discovered_txid"] == txid, "conflicting job identity");
            if let Some(anchor) = anchor {
                if row["discovered_anchor"].is_null() {
                    self.db.execute("UPDATE jobs SET discovered_anchor=?,snapshot_cursor=? WHERE job_id=?", params![anchor, anchor, id])?;
                } else {
                    ensure!(row["discovered_anchor"] == anchor, "conflicting job acceptance anchor");
                }
            }
            Ok(changed == 1)
        })
    }
    pub fn jobs(&self) -> Result<Vec<Value>> {
        let mut rows = self.rows("SELECT * FROM jobs ORDER BY job_id", [])?;
        for r in &mut rows {
            for k in ["manifest", "round_snapshots"] {
                r[k] = serde_json::from_str(field(r, k)?)?;
            }
        }
        Ok(rows)
    }
    pub fn get_cursor(&self) -> Result<Option<String>> {
        self.meta("cursor")
    }
    pub fn set_cursor(&self, value: &str) -> Result<()> {
        text(value, "cursor")?;
        self.write(|| self.set_meta("cursor", value))
    }
}
