//! Read-only terminal evidence for bounded advisory resolution.
use super::*;

#[derive(Clone, Copy)]
pub(crate) enum FiftyDiagnosticResolution {
    Confirmed,
    StoppedUnsent,
}
impl Store {
    pub(crate) fn fifty_diagnostic_resolution(
        &self,
        job: &str,
        txid: &str,
    ) -> Result<Option<FiftyDiagnosticResolution>> {
        let disposition: Option<Option<i64>> = self
            .db
            .query_row(
                r#"SELECT CASE
  WHEN w.status='confirmed' THEN 1
  WHEN w.status='expired'
    AND EXISTS(SELECT 1 FROM wallet_deliveries d
      WHERE d.txid=w.txid AND d.status='prepared'
        AND d.reason='fifty_job_stopped_unsent')
    AND NOT EXISTS(SELECT 1 FROM fifty_conflicts c WHERE c.txid=w.txid)
    THEN 2
END
FROM wallet_transactions w
WHERE w.txid=?2
  AND (EXISTS(SELECT 1 FROM fifty_receipts r WHERE r.txid=w.txid AND r.job_id=?1)
    OR EXISTS(SELECT 1 FROM fifty_admissions a WHERE a.txid=w.txid AND a.job_id=?1))
  AND NOT EXISTS(SELECT 1 FROM fifty_receipts r
    JOIN wallet_transactions p ON p.txid=r.txid
    WHERE r.job_id=?1 AND p.status IN ('prepared','submitted'))
  AND NOT EXISTS(SELECT 1 FROM fifty_admissions a
    JOIN wallet_transactions p ON p.txid=a.txid
    WHERE a.job_id=?1 AND p.status IN ('prepared','submitted'))
LIMIT 1"#,
                params![job, txid],
                |row| row.get(0),
            )
            .optional()?;
        Ok(match disposition.flatten() {
            Some(1) => Some(FiftyDiagnosticResolution::Confirmed),
            Some(2) => Some(FiftyDiagnosticResolution::StoppedUnsent),
            _ => None,
        })
    }
}
