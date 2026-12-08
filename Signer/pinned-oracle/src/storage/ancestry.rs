//! Canonical accepted outputs and descendants reconcile immutable local intents.
use super::*;
use kaspa_consensus_core::tx::Transaction;


pub(super) fn native_intent(payload: &Value, id: &str) -> Result<Transaction> {
    ensure!(
        payload["txid"] == id,
        "Fifty ancestry frozen identity differs"
    );
    let tx: Transaction =
        crate::chain::rpc::to_native_transaction(&payload["transaction"])?.try_into()?;
    ensure!(
        tx.id().to_string() == id,
        "Fifty ancestry transaction identity differs"
    );
    Ok(tx)
}

impl Store {
    /// Canonical self outputs or a known accepted child prove an exact local
    /// intent. Missing liveness alone never authorizes confirmation. Every
    /// repaired confirmation retains its accepting rollback boundary.
    pub fn reconcile_fifty_ancestors(&self) -> Result<usize> {
        self.write(|| {
            let pending = self.fifty_pending_transactions()?;
            if pending.is_empty() {
                return Ok(0);
            }
            let mut parents: BTreeMap<String, Value> = pending.into_iter().map(|row| {
                Ok((field(&row, "txid")?.to_owned(), row["payload"].clone()))
            }).collect::<Result<_>>()?;
            let mut markers = self.confirmation_anchors()?;
            let mut accepted: BTreeMap<String, String> = BTreeMap::new();
            let mut changed = 0;
            // A receipt can already be accepted even when its old job has
            // disappeared and no local descendant spends its surviving outputs.
            for (id, payload) in &parents {
                let canonical: bool = self.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM fifty_cells WHERE txid=?1 AND spent_anchor IS NULL) \
                     OR EXISTS(SELECT 1 FROM fifty_heads WHERE status='ready' \
                     AND json_extract(record,'$.job.outpoint.transactionId')=?1)",
                    [id], |row| row.get(0),
                )?;
                if !canonical { continue; }
                let tx = native_intent(payload, id)?;
                let Some(anchor) = self.fifty_cell_acceptance_anchor(id, &tx)? else { continue };
                self.db.execute("UPDATE wallet_transactions SET status='confirmed' WHERE txid=? AND status IN ('prepared','submitted')", [id])?;
                markers.insert(id.clone(), anchor.clone());
                accepted.insert(id.clone(), anchor);
                changed += 1;
            }
            parents.retain(|id, _| !accepted.contains_key(id));
            let evidence = if parents.is_empty() { Vec::new() } else { self.fifty_evidence()? };
            loop {
                let mut progress = false;
                for child in &evidence {
                    let Some(inputs) = child["transaction"]["inputs"].as_array() else { continue };
                    if !inputs.iter().any(|input| input["previousOutpoint"]["transactionId"]
                        .as_str().is_some_and(|id| parents.contains_key(id))) {
                        continue;
                    }
                    let child_id = field(child, "txid")?;
                    let child_tx = native_intent(child, child_id)?;
                    let anchor = if let Some(anchor) = accepted.get(child_id) {
                        Some(anchor.clone())
                    } else {
                        self.fifty_accepted_evidence_anchor(child_id, &child_tx, &markers)?
                    };
                    let Some(anchor) = anchor else { continue };
                    let proofs = child["input_utxos"].as_array()
                        .context("Fifty ancestry child input proofs required")?;
                    ensure!(proofs.len() == child_tx.inputs.len(), "Fifty ancestry input proof count differs");
                    for (input, proof) in child_tx.inputs.iter().zip(proofs) {
                        let parent_id = input.previous_outpoint.transaction_id.to_string();
                        let Some(parent) = parents.get(&parent_id) else { continue };
                        let parent_tx = native_intent(parent, &parent_id)?;
                        let output = parent_tx.outputs.get(input.previous_outpoint.index as usize)
                            .context("Fifty ancestry parent output missing")?;
                        let (point, entry) = crate::transactions::native::entry(proof)
                            .map_err(|error| anyhow::anyhow!(error.to_string()))?;
                        ensure!(point == input.previous_outpoint
                            && entry.amount == output.value
                            && entry.script_public_key == output.script_public_key
                            && entry.covenant_id == output.covenant.map(|binding| binding.covenant_id)
                            && !entry.is_coinbase,
                            "Fifty ancestry child input differs from exact parent output");
                        // Prefer a surviving direct accepted origin, when
                        // canonical stored cells independently corroborate it.
                        let parent_anchor = self.fifty_cell_acceptance_anchor(&parent_id, &parent_tx)?
                            .unwrap_or_else(|| anchor.clone());
                        self.db.execute("UPDATE wallet_transactions SET status='confirmed' WHERE txid=? AND status IN ('prepared','submitted')", [&parent_id])?;
                        markers.insert(parent_id.clone(), parent_anchor.clone());
                        accepted.insert(parent_id.clone(), parent_anchor);
                        parents.remove(&parent_id);
                        changed += 1;
                        progress = true;
                    }
                }
                if !progress { break }
            }
            if changed > 0 {
                self.set_confirmation_anchors(&markers)?;
            }
            Ok(changed)
        })
    }
}
