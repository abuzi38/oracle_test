//! Archived payloads are hints until independently matched to accepted state.
use super::*;
use kaspa_consensus_core::tx::Transaction;

fn matches_cell(cell: &crate::fifty::ChainCell, id: &str, tx: &Transaction) -> Result<()> {
    ensure!(
        cell.outpoint.transaction_id.to_string() == id,
        "Fifty ancestry accepted cell identity differs"
    );
    crate::fifty::adapter_for_cell(cell)?;
    let output = tx
        .outputs
        .get(cell.outpoint.index as usize)
        .context("Fifty ancestry accepted output missing")?;
    ensure!(
        cell.utxo.amount == output.value
            && cell.utxo.script_public_key == output.script_public_key
            && cell.utxo.covenant_id == output.covenant.map(|binding| binding.covenant_id)
            && !cell.utxo.is_coinbase,
        "Fifty ancestry accepted cell differs from frozen output"
    );
    Ok(())
}

impl Store {
    pub(super) fn fifty_accepted_evidence_anchor(
        &self,
        id: &str,
        tx: &Transaction,
        markers: &BTreeMap<String, String>,
    ) -> Result<Option<String>> {
        let confirmed: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM wallet_transactions WHERE txid=? AND status='confirmed')",
            [id],
            |row| row.get(0),
        )?;
        if confirmed && let Some(anchor) = markers.get(id) {
            let retained: bool = self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM scan_history WHERE anchor=?)",
                [anchor],
                |row| row.get(0),
            )?;
            if retained {
                return Ok(Some(anchor.clone()));
            }
        }
        self.fifty_cell_acceptance_anchor(id, tx)
    }

    pub(super) fn fifty_cell_acceptance_anchor(
        &self,
        id: &str,
        tx: &Transaction,
    ) -> Result<Option<String>> {
        // These are current accepted cells written only by apply_scan and
        // removed on rollback. Metadata discovery hints cannot create them.
        // Cells older than the retained reorg suffix remain accepted evidence;
        // spending a cell removes its authority from this current-state path.
        if let Some(row) = self.rows(
            "SELECT output_index,cell,anchor FROM fifty_cells WHERE txid=? AND spent_anchor IS NULL ORDER BY output_index",
            [id],
        )?.into_iter().next() {
            let cell: crate::fifty::ChainCell = serde_json::from_str(field(&row, "cell")?)?;
            ensure!(i64::from(cell.outpoint.index) == integer(&row["output_index"])?,
                "Fifty ancestry accepted cell index differs");
            matches_cell(&cell, id, tx)?;
            let anchor = field(&row, "anchor")?;
            crate::config::hex32(&json!(anchor))?;
            return Ok(Some(anchor.to_owned()));
        }
        // A ready accepted job head can also corroborate a child whose local
        // delivery row was already pruned. Quarantined/closed hints cannot.
        if let Some(row) = self.rows(
            "SELECT record,anchor FROM fifty_heads WHERE status='ready' AND json_extract(record,'$.job.outpoint.transactionId')=?",
            [id],
        )?.into_iter().next() {
            let record: Value = serde_json::from_str(field(&row, "record")?)?;
            let cell: crate::fifty::ChainCell = serde_json::from_value(record["job"].clone())?;
            matches_cell(&cell, id, tx)?;
            crate::fifty::adapter_for_cell(&cell)?.validate_job(&cell)?;
            let anchor = field(&row, "anchor")?;
            crate::config::hex32(&json!(anchor))?;
            return Ok(Some(anchor.to_owned()));
        }
        Ok(None)
    }
}
