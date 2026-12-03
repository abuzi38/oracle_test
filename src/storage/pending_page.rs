//! Bounded decoding of pending financial intents; scalar ownership still covers
//! the complete set, including unusually large imported journals.
use super::*;
impl Store {
    pub(crate) fn fifty_pending_summary(&self) -> Result<(usize, bool)> {
        let (activations, shared): (i64, bool) = self.db.query_row(
            "SELECT coalesce(sum(CASE WHEN json_type(w.payload,'$.fifty_activation_request')='object' \
             THEN 1 ELSE 0 END),0),coalesce(max(CASE WHEN \
             json_type(w.payload,'$.fifty_activation_request')='object' THEN 0 ELSE 1 END),0) \
             FROM wallet_transactions w WHERE w.status IN ('prepared','submitted') AND \
             (EXISTS(SELECT 1 FROM fifty_receipts WHERE txid=w.txid) OR \
              EXISTS(SELECT 1 FROM fifty_admissions WHERE txid=w.txid))",
            [], |row| Ok((row.get(0)?,row.get(1)?)),
        )?;
        Ok((usize::try_from(activations)?, shared))
    }
    pub(crate) fn fifty_job_pending(&self, id: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM wallet_transactions w WHERE w.status IN ('prepared','submitted') \
             AND (EXISTS(SELECT 1 FROM fifty_receipts WHERE txid=w.txid AND job_id=?1) OR \
                  EXISTS(SELECT 1 FROM fifty_admissions WHERE txid=w.txid AND job_id=?1)))",
            [id], |row| row.get(0),
        )?)
    }
    pub(crate) fn fifty_pending_page(
        &self,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Value>> {
        self.pending_page(after, limit, true)
    }
    pub(crate) fn operator_pending_page(
        &self,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Value>> {
        self.pending_page(after, limit, false)
    }
    fn pending_page(&self, after: Option<&str>, limit: usize, fifty: bool) -> Result<Vec<Value>> {
        ensure!((1..=1024).contains(&limit), "invalid pending page size");
        let branch = if fifty {
            "w.status IN ('prepared','submitted') AND \
             (EXISTS(SELECT 1 FROM fifty_receipts WHERE txid=w.txid) OR \
              EXISTS(SELECT 1 FROM fifty_admissions WHERE txid=w.txid))"
        } else {
            "w.status='submitted' AND NOT EXISTS(SELECT 1 FROM fifty_receipts WHERE txid=w.txid) \
             AND NOT EXISTS(SELECT 1 FROM fifty_admissions WHERE txid=w.txid)"
        };
        let sql = format!(
            "SELECT w.*,coalesce((SELECT job_id FROM fifty_receipts WHERE txid=w.txid),\
            (SELECT job_id FROM fifty_admissions WHERE txid=w.txid)) AS job_id \
            FROM wallet_transactions w WHERE {branch} AND w.txid>?1 \
            AND (?2 IS NULL OR w.txid<=?2) ORDER BY w.txid LIMIT ?3"
        );
        let mut rows = self.rows(
            &sql,
            params![after.unwrap_or(""), Option::<&str>::None, limit as i64],
        )?;
        if let Some(after) = after
            && rows.len() < limit
        {
            rows.extend(self.rows(&sql, params!["", Some(after), (limit - rows.len()) as i64])?);
        }
        for row in &mut rows {
            row["payload"] = serde_json::from_str(field(row, "payload")?)?;
        }
        Ok(rows)
    }
}

#[cfg(test)]
#[path = "pending_page_tests.rs"]
mod tests;
