//! Recognition of accepted Fifty2/Fifty3 job covenants. This module never spends.
use crate::{chain::TxMeta, store::JobUpdate};
use anyhow::{Context, Result, ensure};
use kaspa_consensus_core::tx::Transaction;
use oracle_node::fifty::{ChainCell, FiftyAdapter, Origin, parse_manifest_payload};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// Authenticates job genesis and successors using the Oracle Node's pinned programs.
pub struct Recognizer {
    adapters: [FiftyAdapter; 3],
}

impl Recognizer {
    pub fn new() -> Result<Self> {
        let adapters = [
            oracle_node::fifty_v2::embedded()?,
            oracle_node::fifty_v3::embedded()?,
            oracle_node::fifty_v4::embedded()?,
        ];
        for adapter in &adapters {
            adapter.builder()?;
        }
        Ok(Self { adapters })
    }

    /// `current` must contain the internal phase-0 and phase-1 tracking rows.
    /// Only phase 1 is exposed by storage; phase 0 is needed to follow activation.
    pub fn recognize(
        &self,
        tx: &Transaction,
        meta: &TxMeta,
        current: &[Value],
    ) -> Result<Vec<JobUpdate>> {
        let known: BTreeSet<String> = current
            .iter()
            .filter_map(|row| row["id"].as_str().map(str::to_owned))
            .collect();
        self.recognize_candidates(tx, meta, current, &known)
    }

    pub fn recognize_candidates(
        &self,
        tx: &Transaction,
        meta: &TxMeta,
        current: &[Value],
        known: &BTreeSet<String>,
    ) -> Result<Vec<JobUpdate>> {
        ensure!(
            tx.id().to_string() == meta.txid,
            "job transaction identity differs"
        );
        ensure!(meta.acceptance_daa_score > 0, "job acceptance DAA missing");
        let mut updates = Vec::new();
        let mut changed = BTreeSet::new();

        for row in current {
            let previous: ChainCell = serde_json::from_value(row["_cell"].clone())
                .context("stored job cell is invalid")?;
            if !tx
                .inputs
                .iter()
                .any(|i| i.previous_outpoint == previous.outpoint)
            {
                continue;
            }
            let adapter = oracle_node::fifty::adapter_for_cell(&previous)?;
            let profile = &row["manifest"]["profile"];
            ensure!(
                oracle_node::fifty_manifest::is_supported(profile)
                    && profile == adapter.profile()
                    && oracle_node::fifty_manifest::reward_sompi(&row["manifest"])?
                        == adapter.reward(&previous)?,
                "stored job manifest/program profile differs"
            );
            let previous_view = adapter.validate_job(&previous)?;
            ensure!(
                hex::encode(previous_view.manifest_hash)
                    == oracle_node::fifty_manifest::hash(&row["manifest"])?
                    && previous_view.network
                        == oracle_node::governance::network_id("kaspa-mainnet"),
                "stored job manifest/network binding differs"
            );
            let origin: Origin = serde_json::from_value(row["_origin"].clone())
                .context("stored job origin is invalid")?;
            adapter.validate_job_origin(&previous, &origin)?;
            let id = previous.id()?.to_string();
            ensure!(row["id"] == id, "stored job ID differs from covenant");
            let cell = adapter
                .derive_job_successor(&previous, tx, meta.acceptance_daa_score)?
                .with_context(|| {
                    format!("tracked job {id} spent without authenticated successor")
                })?;
            adapter.validate_job_origin(&cell, &origin)?;
            let view = adapter.validate_job(&cell)?;
            // A full job accepts no further answer; finalized jobs are terminal.
            if view.phase >= 2 {
                updates.push(JobUpdate::Remove { id: id.clone() });
            } else {
                let mut next = row.clone();
                if previous_view.phase == 0 && view.phase == 1 {
                    let (pledge, token) = adapter
                        .discover_job_companions(&cell, tx, meta.acceptance_daa_score)
                        .context("accepted activation companions differ")?;
                    next["_pledge"] = serde_json::to_value(pledge)?;
                    next["_token"] = serde_json::to_value(token)?;
                }
                next["phase"] = json!(view.phase);
                next["answer_count"] = json!(view.count);
                next["current_outpoint"] = public_point(&cell);
                next["pool_sompi"] = json!(cell.utxo.amount.to_string());
                next["_cell"] = serde_json::to_value(cell)?;
                next["last_seen"] = serde_json::to_value(meta)?;
                updates.push(JobUpdate::Upsert {
                    id: id.clone(),
                    value: next,
                });
            }
            changed.insert(id);
        }

        // A manifest is a discovery hint, never a proof. The pinned adapter
        // authenticates the native covenant, genesis origin and companions.
        let Ok(Some((manifest, _))) = parse_manifest_payload(&tx.payload) else {
            return Ok(updates);
        };
        for adapter in &self.adapters {
            if manifest["profile"] != adapter.profile() {
                continue;
            }
            for (cell, origin) in adapter.discover_jobs(&manifest, tx, meta.acceptance_daa_score)? {
                let view = adapter.validate_job(&cell)?;
                if adapter.reward(&cell)? != oracle_node::fifty_manifest::reward_sompi(&manifest)? {
                    continue;
                }
                // Starting at the live cursor must not import a pre-existing
                // job merely because a later transaction repeats its manifest.
                if view.phase != 0 {
                    continue;
                }
                let id = cell.id()?.to_string();
                if changed.contains(&id) || known.contains(&id) {
                    continue;
                }
                let Ok((pledge, token)) =
                    adapter.discover_job_companions(&cell, tx, meta.acceptance_daa_score)
                else {
                    continue;
                };
                let row = json!({
                    "id": id,
                    "manifest": manifest,
                    "phase": 0,
                    "answer_count": 0,
                    "first_seen": meta,
                    "last_seen": meta,
                    "genesis_txid": meta.txid,
                    "current_outpoint": public_point(&cell),
                    "pool_sompi": cell.utxo.amount.to_string(),
                    "_cell": cell,
                    "_origin": origin,
                    "_pledge": pledge,
                    "_token": token,
                });
                updates.push(JobUpdate::Upsert { id, value: row });
            }
        }
        Ok(updates)
    }
}

fn public_point(cell: &ChainCell) -> Value {
    json!({"transactionId":cell.outpoint.transaction_id.to_string(),"index":cell.outpoint.index})
}
