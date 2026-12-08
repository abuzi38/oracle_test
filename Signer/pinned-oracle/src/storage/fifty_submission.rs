//! The final local gate and submission marker share one atomic write. No RPC
//! belongs in this callback: dispatch begins only after the commit returns.
use super::*;

impl Store {
    pub(crate) fn begin_wallet_submission_checked(
        &self,
        payload: &Value,
        final_local_gate: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.begin_wallet_submission_changed(payload, final_local_gate)
            .map(|_| ())
    }

    pub(crate) fn begin_wallet_submission_changed(
        &self,
        payload: &Value,
        final_local_gate: impl FnOnce() -> Result<()>,
    ) -> Result<bool> {
        let txid = field(payload, "txid")?;
        let raw = canonical(payload)?;
        self.write(|| {
            let known = self
                .wallet_transaction(txid)?
                .context("submission intent missing")?;
            ensure!(
                matches!(known["status"].as_str(), Some("prepared" | "submitted"))
                    && canonical(&known["payload"])? == raw,
                "submission intent changed"
            );
            // A concurrent sender's committed submitted/unknown state is never
            // reverted: rollback restores precisely the state at BEGIN IMMEDIATE.
            let changed = known["status"] == "prepared";
            self.begin_wallet_submission(txid)?;
            final_local_gate()?;
            Ok(changed)
        })
    }


    pub(crate) fn begin_fifty_submission_changed(
        &self,
        job: &str,
        payload: &Value,
        final_local_gate: impl FnOnce() -> Result<()>,
    ) -> Result<bool> {
        let txid = field(payload, "txid")?;
        self.begin_wallet_submission_changed(payload, || {
            let linked: bool = self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM fifty_receipts WHERE txid=?1 AND job_id=?2)
                 OR EXISTS(SELECT 1 FROM fifty_admissions WHERE txid=?1 AND job_id=?2)",
                params![txid, job],
                |row| row.get(0),
            )?;
            ensure!(linked, "Fifty submission job changed");
            final_local_gate()
        })
    }
}
