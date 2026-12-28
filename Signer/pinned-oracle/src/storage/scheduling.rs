use super::*;

impl Store {
    /// Count hot tracked heads without querying unrelated wallet/report tables.
    pub fn fifty_job_count(&self) -> Result<u64> {
        Ok(self
            .db
            .query_row("SELECT count(*) FROM fifty_heads", [], |row| row.get(0))?)
    }
    /// A scheduling hint only; the executor still validates every live input,
    /// schedule and financial intent before performing work.
    pub fn has_executor_work(&self, now: u64) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM wallet_transactions w WHERE w.status='submitted' \
             OR (w.status='prepared' AND (EXISTS(SELECT 1 FROM fifty_receipts r WHERE r.txid=w.txid) \
             OR EXISTS(SELECT 1 FROM fifty_admissions a WHERE a.txid=w.txid)))) \
             OR EXISTS(SELECT 1 FROM fifty_heads h WHERE h.status='ready' \
             AND NOT EXISTS(SELECT 1 FROM fifty_job_rejections r WHERE r.job_id=h.job_id) \
             AND json_extract(h.record,'$.manifest.profile') IN (?1,'oracle-fifty-atomic/3','oracle-fifty-atomic/4') \
             AND json_type(h.record,'$.manifest.query_at')='integer' \
             AND json_extract(h.record,'$.manifest.query_at')>=0 \
             AND json_extract(h.record,'$.manifest.query_at')<=?2) \
             OR EXISTS(SELECT 1 FROM fifty_observations o JOIN fifty_heads h USING(job_id) \
             WHERE h.status!='closed' AND NOT EXISTS(SELECT 1 FROM fifty_job_rejections r WHERE r.job_id=h.job_id))",
            params![crate::fifty_manifest::PROFILE_V2, i64::try_from(now)?],
            |row| row.get(0),
        )?)
    }
    /// A bounded keyset page; wrap once so every due job eventually gets a turn.
    pub fn fifty_ready_jobs(
        &self,
        after: Option<&str>,
        limit: usize,
        now: u64,
    ) -> Result<Vec<Value>> {
        ensure!((1..=1024).contains(&limit), "invalid Fifty page size");
        let now = i64::try_from(now)?;
        let mut page = self.ready_page(after.unwrap_or(""), None, limit, now)?;
        if let Some(after) = after
            && page.len() < limit
        {
            page.extend(self.ready_page("", Some(after), limit - page.len(), now)?);
        }
        for row in &mut page {
            row["record"] = serde_json::from_str(field(row, "record")?)?;
        }
        Ok(page)
    }
    fn ready_page(
        &self,
        after: &str,
        through: Option<&str>,
        limit: usize,
        now: i64,
    ) -> Result<Vec<Value>> {
        self.rows(
            "SELECT job_id,record,status,anchor FROM fifty_heads \
             WHERE status='ready' AND NOT EXISTS(SELECT 1 FROM fifty_job_rejections r WHERE r.job_id=fifty_heads.job_id) \
             AND json_extract(record,'$.manifest.profile') IN (?1,'oracle-fifty-atomic/3','oracle-fifty-atomic/4') \
             AND json_type(record,'$.manifest.query_at')='integer' \
             AND json_extract(record,'$.manifest.query_at')>=0 \
             AND json_extract(record,'$.manifest.query_at')<=?2 AND job_id>?3 \
             AND (?4 IS NULL OR job_id<=?4) ORDER BY job_id LIMIT ?5",
            params![
                crate::fifty_manifest::PROFILE_V2,
                now,
                after,
                through,
                limit as i64
            ],
        )
    }
    pub fn has_fifty_due(&self, now: u64) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM fifty_heads \
             WHERE status='ready' AND NOT EXISTS(SELECT 1 FROM fifty_job_rejections r WHERE r.job_id=fifty_heads.job_id) \
             AND json_extract(record,'$.manifest.profile') IN (?1,'oracle-fifty-atomic/3','oracle-fifty-atomic/4') \
             AND json_type(record,'$.manifest.query_at')='integer' \
             AND json_extract(record,'$.manifest.query_at')>=0 \
             AND json_extract(record,'$.manifest.query_at')<=?2)",
            params![crate::fifty_manifest::PROFILE_V2, i64::try_from(now)?],
            |row| row.get(0),
        )?)
    }
    pub fn next_fifty_query(&self, now: u64) -> Result<Option<u64>> {
        let value: Option<i64> = self.db.query_row(
            "SELECT min(json_extract(record,'$.manifest.query_at')) FROM fifty_heads \
             WHERE status='ready' AND NOT EXISTS(SELECT 1 FROM fifty_job_rejections r WHERE r.job_id=fifty_heads.job_id) \
             AND json_extract(record,'$.manifest.profile') IN (?1,'oracle-fifty-atomic/3','oracle-fifty-atomic/4') \
             AND json_type(record,'$.manifest.query_at')='integer' \
             AND json_extract(record,'$.manifest.query_at')>=0 \
             AND json_extract(record,'$.manifest.query_at')>?2",
            params![crate::fifty_manifest::PROFILE_V2, i64::try_from(now)?],
            |row| row.get(0),
        )?;
        value.map(u64::try_from).transpose().map_err(Into::into)
    }
}
