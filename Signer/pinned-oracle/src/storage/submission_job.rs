//! Indexed lookup of financial intent ownership, independent of job payload lifetime.
use super::*;
impl Store {
    pub(crate) fn fifty_submission_jobs(&self, txid: &str) -> Result<Vec<String>> {
        crate::config::hex32(&json!(txid))?;
        self.rows(
            "SELECT job_id FROM fifty_receipts WHERE txid=?1 UNION SELECT job_id FROM fifty_admissions WHERE txid=?1",
            [txid],
        )?
        .iter()
        .map(|row| Ok(field(row, "job_id")?.to_owned()))
        .collect()
    }
}
