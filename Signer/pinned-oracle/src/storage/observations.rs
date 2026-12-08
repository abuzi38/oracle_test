//! Durable unsigned observations, independent of network fee/signing availability.
use super::*;
impl Store {
    pub fn collected_round(&self, id: &str, round: i64) -> Result<Option<Value>> {
        let mut rows = self.rows(
            "SELECT * FROM collected_rounds WHERE job_id=? AND round_index=?",
            params![id, round],
        )?;
        if let Some(row) = rows.first_mut() {
            row["record"] = serde_json::from_str(field(row, "record")?)?;
            row["observation"] = serde_json::from_str(field(row, "observation")?)?;
        }
        Ok(rows.pop())
    }
    /// Freeze the first collection before fee estimation or transaction assembly.
    pub fn save_collected_round(
        &self,
        id: &str,
        round: i64,
        record: &Value,
        observation: &Value,
        deadline: u64,
    ) -> Result<()> {
        ensure!(round >= 0, "negative collected round");
        let time = &record["manifest"]["time"];
        let step = crate::config::uint(&time["step"])?;
        let target = crate::config::uint(&time["start"])?
            .checked_add(
                (round as u64)
                    .checked_mul(step)
                    .context("collected round overflow")?,
            )
            .context("collected round overflow")?;
        let expected_deadline = target
            .checked_add(time["deadline"].as_u64().unwrap_or(step.min(120)))
            .context("collected deadline overflow")?;
        ensure!(
            target < crate::config::uint(&time["end"])? && deadline == expected_deadline,
            "collected round deadline differs"
        );
        let record_raw = canonical(record)?;
        let observation_raw = canonical(observation)?;
        ensure!(
            record_raw.len().saturating_add(observation_raw.len()) as i64
                <= self.limits["max_report_bytes"],
            "collected observation exceeds byte limit"
        );
        self.write(|| {
            let current = self.jobs()?.into_iter().find(|r| r["job_id"] == id).context("collected job missing")?;
            ensure!(current["manifest"] == record["manifest"] && current["discovered_anchor"] == record["discovered_anchor"], "collected job changed");
            if self.get_report(id,round)?.is_some() || self.collected_round(id,round)?.is_some() { return Ok(()); }
            let count: i64 = self.db.query_row("SELECT count(*) FROM collected_rounds",[],|r|r.get(0))?;
            let bytes: i64 = self.db.query_row("SELECT coalesce(sum(length(CAST(record AS BLOB))+length(CAST(observation AS BLOB))),0) FROM collected_rounds",[],|r|r.get(0))?;
            ensure!(count < self.limits["max_reports"] && bytes + record_raw.len() as i64 + observation_raw.len() as i64 <= self.limits["max_outbox_bytes"], "collected observation capacity reached");
            self.db.execute("INSERT INTO collected_rounds VALUES(?,?,?,?,?)",params![id,round,record_raw,observation_raw,i64::try_from(deadline)?])?;
            Ok(())
        })
    }
    /// Signed reports own their immutable payload; expired unsigned work holds no inputs.
    pub fn pending_collected_rounds(&self, time: u64) -> Result<Vec<Value>> {
        self.write(|| {
            self.db.execute(concat!(
"DELETE FROM collected_rounds WHERE deadline<=? OR EXISTS(SELECT 1 FROM reports r WHERE ",
"r.job_id=collected_rounds.job_id AND r.round_index=collected_rounds.round_index)"
),[i64::try_from(time)?])?;
            let mut rows = self.rows(
                "SELECT * FROM collected_rounds ORDER BY job_id,round_index",
                [],
            )?;
            for row in &mut rows {
                row["record"] = serde_json::from_str(field(row, "record")?)?;
                row["observation"] = serde_json::from_str(field(row, "observation")?)?;
            }
            Ok(rows)
        })
    }
}
