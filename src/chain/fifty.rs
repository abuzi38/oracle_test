//! Atomic-profile validation on the same authoritative accepted-chain snapshot.
use super::*;
use crate::fifty::ChainCell;
#[cfg(test)]
use crate::fifty::FiftyAdapter;
use kaspa_consensus_core::tx::Transaction;
impl Chain {
    /// A serialized public cell is an archive hint until the own indexed node proves it.
    pub fn live_fifty_cell(&self, cell: &ChainCell) -> Result<Option<ChainCell>> {
        crate::fifty::adapter_for_cell(cell)?;
        let address = address(cell.utxo.script_public_key.script())?;
        let response = self
            .rpc
            .call("getUtxosByAddresses", &json!({"addresses":[address]}))?;
        let rows = response["entries"]
            .as_array()
            .context("Fifty live UTXOs missing")?;
        ensure!(rows.len() <= 10000, "Fifty UTXO response exceeds capacity");
        let mut found = None;
        for row in rows {
            if row["outpoint"]["transactionId"] != cell.outpoint.transaction_id.to_string()
                || row["outpoint"]["index"] != cell.outpoint.index
            {
                continue;
            }
            ensure!(found.is_none(), "duplicate Fifty live proof");
            let (point, entry) =
                crate::wallet::native::entry(row).map_err(|e| anyhow::anyhow!(e.to_string()))?;
            ensure!(
                entry.amount == cell.utxo.amount
                    && entry.script_public_key == cell.utxo.script_public_key
                    && entry.covenant_id == cell.utxo.covenant_id
                    && !entry.is_coinbase
                    && entry.block_daa_score > 0,
                "Fifty live identity differs"
            );
            found = Some(ChainCell {
                actor: cell.actor.clone(),
                state: cell.state.clone(),
                outpoint: point,
                utxo: entry,
            });
        }
        Ok(found)
    }
    pub(crate) fn fifty_updates(&self, store: &Store, events: &[Value]) -> Result<Vec<Value>> {
        let current = crate::fifty_v2::embedded()?;
        let profiles = [(crate::fifty_manifest::PROFILE_V2, &current)];
        let mut heads: BTreeMap<String, Value> = store
            .fifty_heads_for_events(events)?
            .into_iter()
            .filter(|r| {
                r["record"]["manifest"]["profile"] == crate::fifty_manifest::PROFILE_V2
                    || r["record"]["refund_proof"] == true
            })
            .map(|r| Ok((text(&r["job_id"])?.to_owned(), r["record"].clone())))
            .collect::<Result<_>>()?;
        let mut updates = vec![];
        for event in events {
            let payload = event["transaction"]["payload"]
                .as_str()
                .and_then(|s| hex::decode(s).ok())
                .unwrap_or_default();
            let manifest = crate::fifty::parse_manifest_payload(&payload)
                .unwrap_or(None)
                .map(|(manifest, _)| manifest);
            let tracked_points: BTreeSet<_> = heads
                .values()
                .filter_map(|record| {
                    serde_json::from_value::<ChainCell>(record["job"].clone()).ok()
                })
                .map(|cell| {
                    (
                        cell.outpoint.transaction_id.to_string(),
                        cell.outpoint.index as u64,
                    )
                })
                .collect();
            let tracked = event["transaction"]["inputs"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|input| {
                    let point = &input["previousOutpoint"];
                    match (point["transactionId"].as_str(), point["index"].as_u64()) {
                        (Some(id), Some(index)) => tracked_points.contains(&(id.to_owned(), index)),
                        _ => false,
                    }
                });
            if manifest.is_none() && !tracked {
                continue;
            }
            // Consensus creates accepted outputs at the accepting block's POV
            // DAA score, not at the containing (selected-parent/merge) block's
            // score. A spent genesis cannot be repaired through live UTXO RPC.
            let daa = uint(&event["acceptance_daa_score"])
                .context("Fifty accepting-block DAA score missing")?;
            ensure!(daa > 0, "Fifty accepting-block DAA score must be positive");
            let tx: Transaction = rpc::to_native_transaction(&event["transaction"])?.try_into()?;
            ensure!(
                event["txid"] == tx.id().to_string(),
                "Fifty accepted transaction identity differs"
            );
            let mut changed = BTreeSet::new();
            for (id, record) in &mut heads {
                let previous: ChainCell = serde_json::from_value(record["job"].clone())?;
                if !tx
                    .inputs
                    .iter()
                    .any(|i| i.previous_outpoint == previous.outpoint)
                {
                    continue;
                }
                let adapter = crate::fifty::adapter_for_cell(&previous)?;
                let previous_view = adapter.validate_job(&previous)?;
                let refund_proof = record["refund_proof"] == true;
                if refund_proof {
                    ensure!(
                        previous_view.phase >= 3
                            && previous_view.network
                                == crate::governance::network_id(&self.network),
                        "refund proof is not a terminal current-network job"
                    );
                    adapter.validate_job_origin(
                        &previous,
                        &serde_json::from_value(record["job_origin"].clone())?,
                    )?;
                }
                let profile = crate::fifty_manifest::PROFILE_V2;
                record["profile"] = json!(profile);
                let mut next = adapter
                    .derive_job_successor(&previous, &tx, daa)
                    .unwrap_or(None);
                if next.is_none()
                    && let Some(prepared) =
                        store.fifty_archived_transaction(&tx.id().to_string())?
                {
                    let states: Vec<(u32, String, crate::fifty::State)> =
                        serde_json::from_value(prepared["next_states"].clone())?;
                    for (index, actor, state) in states {
                        if actor != crate::fifty::JOB {
                            continue;
                        }
                        let candidate =
                            crate::fifty::ChainCell::from_tx(&tx, index, daa, actor, state)?;
                        if candidate.id()? == previous.id()?
                            && adapter.validate_job(&candidate).is_ok()
                        {
                            next = Some(candidate);
                            break;
                        }
                    }
                }
                let status = if let Some(cell) = next {
                    let view = match adapter.validate_job(&cell) {
                        Ok(view) if !refund_proof || view.phase >= 3 => view,
                        _ if refund_proof => {
                            updates.push(unresolved_refund_update(id, record, event));
                            changed.insert(id.clone());
                            continue;
                        }
                        Err(error) => return Err(error),
                        Ok(_) => unreachable!(),
                    };
                    if view.phase == 1 && adapter.validate_job(&previous)?.phase == 0 {
                        if let Ok((pledge, token)) =
                            adapter.discover_job_companions(&cell, &tx, daa)
                        {
                            record["pledge"] = serde_json::to_value(pledge)?;
                            record["token"] = serde_json::to_value(token)?;
                        } else {
                            updates.push(json!({"job_id":id,"anchor":event["accepting_block"],"txid":event["txid"],"status":"unknown","record":record}));
                            changed.insert(id.clone());
                            continue;
                        }
                    }
                    record["job"] = serde_json::to_value(cell)?;
                    let fields = record
                        .as_object_mut()
                        .context("Fifty record object required")?;
                    fields.remove("anchor_spent");
                    fields.remove("refund_unresolved");
                    if view.phase >= 3 { "closed" } else { "ready" }
                } else if profile == crate::fifty_manifest::PROFILE_V2
                    && previous_view.phase >= 3
                    && !tx.outputs.iter().any(|o| {
                        o.covenant
                            .is_some_and(|c| Some(c.covenant_id) == previous.utxo.covenant_id)
                    })
                {
                    // The pinned Fifty2 terminal program permits an authorized
                    // no-successor anchor redemption. Keep the final result and
                    // journal its spent evidence so a reorg can restore the UTXO.
                    record
                        .as_object_mut()
                        .context("Fifty record object required")?
                        .remove("refund_unresolved");
                    record["anchor_spent"] = json!({"txid":tx.id().to_string(),"anchor":event["accepting_block"],"outpoint":previous.outpoint});
                    "closed"
                } else {
                    if refund_proof {
                        updates.push(unresolved_refund_update(id, record, event));
                        changed.insert(id.clone());
                        continue;
                    }
                    "unknown"
                };
                updates.push(json!({"job_id":id,"anchor":event["accepting_block"],"txid":event["txid"],"status":status,"record":record}));
                changed.insert(id.clone());
            }
            // Activation binds the complete raw canonical manifest. Contract
            // genesis may additionally advertise the authenticated caller ID.
            if let Some(manifest) = manifest {
                for (profile, adapter) in profiles {
                    if manifest["profile"] != profile {
                        continue;
                    }
                    for (job, origin) in adapter
                        .discover_jobs(&manifest, &tx, daa)
                        .unwrap_or_default()
                    {
                        let view = adapter.validate_job(&job)?;
                        if hex::encode(view.manifest_hash)
                            != crate::fifty_manifest::hash(&manifest)?
                            || view.network != crate::governance::network_id(&self.network)
                        {
                            continue;
                        }
                        let id = job.id()?.to_string();
                        if changed.contains(&id) || store.fifty_job_retired(&id)? {
                            // A finalized job deliberately removed after its
                            // recovery window must not return through replay or
                            // another accepted advertisement of the same cell.
                            continue;
                        }
                        let companions = if view.phase < 3 {
                            match adapter.discover_job_companions(&job, &tx, daa) {
                                Ok(c) => Some(c),
                                Err(_) => continue,
                            }
                        } else {
                            None
                        };
                        // Every sibling uses this acceptance snapshot's DAA. A later
                        // live read can already belong to a replacement branch;
                        // signing validates current input proofs independently.
                        let mut record = json!({
                        "profile":profile,
                        "manifest":manifest,
                        "job":job,
                        "job_origin":origin,
                        "genesis_txid":if view.phase==0{
                        Some(tx.id().to_string())
                        }else{
                        None
                        }
                        });
                        if let Some((pledge, token)) = companions {
                            record["pledge"] = serde_json::to_value(pledge)?;
                            record["token"] = serde_json::to_value(token)?;
                        }
                        heads.insert(id.clone(), record.clone());
                        updates.push(json!({
                        "job_id":id,
                        "anchor":event[
                        "accepting_block"
                        ],
                        "txid":event[
                        "txid"
                        ],
                        "status":if view.phase>=3{
                        "closed"
                        }else{
                        "ready"
                        },
                        "record":record
                        }));
                    }
                }
            }
        }
        Ok(updates)
    }
}

fn unresolved_refund_update(id: &str, record: &mut Value, event: &Value) -> Value {
    // Unknown successor data blocks this financial claim only. Preserve its
    // last authenticated cell for recovery and let unrelated discovery proceed.
    record["refund_unresolved"] = json!({
        "txid":event["txid"],
        "anchor":event["accepting_block"],
        "reason":"successor_unavailable"
    });
    json!({"job_id":id,"anchor":event["accepting_block"],
        "txid":event["txid"],"status":"closed","record":record})
}
#[cfg(test)]
#[path = "fifty_profile_tests.rs"]
mod profile_tests;
#[cfg(test)]
#[path = "fifty_tests.rs"]
mod tests;
