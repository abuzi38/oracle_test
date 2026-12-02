//! Atomic-profile validation on the same authoritative accepted-chain snapshot.
use super::*;
use crate::fifty::{ChainCell, FiftyAdapter};
use kaspa_consensus_core::tx::Transaction;
impl Chain {
    /// A serialized public cell is an archive hint until the own indexed node proves it.
    pub fn live_fifty_cell(&self, cell: &ChainCell) -> Result<Option<ChainCell>> {
        FiftyAdapter::embedded()?.validate_cell(cell)?;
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
        let adapter = FiftyAdapter::embedded()?;
        let mut heads: BTreeMap<String, Value> = store
            .fifty_jobs()?
            .into_iter()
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
                    let view = adapter.validate_job(&cell)?;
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
                    if view.phase >= 3 { "closed" } else { "ready" }
                } else {
                    "unknown"
                };
                updates.push(json!({"job_id":id,"anchor":event["accepting_block"],"txid":event["txid"],"status":status,"record":record}));
                changed.insert(id.clone());
            }
            // Activation binds the complete raw canonical manifest. Contract
            // genesis may additionally advertise the authenticated caller ID.
            if let Some(manifest) = manifest {
                for (job, origin) in adapter
                    .discover_jobs(&manifest, &tx, daa)
                    .unwrap_or_default()
                {
                    let view = adapter.validate_job(&job)?;
                    if hex::encode(view.manifest_hash) != crate::fifty_manifest::hash(&manifest)?
                        || view.network != crate::governance::network_id(&self.network)
                    {
                        continue;
                    }
                    let id = job.id()?.to_string();
                    if changed.contains(&id) {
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
                    let mut record = json!({"manifest":manifest,"job":job,"job_origin":origin,"genesis_txid":if view.phase==0{Some(tx.id().to_string())}else{None}});
                    if let Some((pledge, token)) = companions {
                        record["pledge"] = serde_json::to_value(pledge)?;
                        record["token"] = serde_json::to_value(token)?;
                    }
                    heads.insert(id.clone(), record.clone());
                    updates.push(json!({"job_id":id,"anchor":event["accepting_block"],"txid":event["txid"],"status":if view.phase>=3{"closed"}else{"ready"},"record":record}));
                }
            }
        }
        Ok(updates)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use argent_runtime::state;
    use kaspa_consensus_core::{
        subnets::SUBNETWORK_ID_NATIVE,
        tx::{GenesisCovenantGroup, TransactionInput, TransactionOutpoint},
    };
    struct NoRpc;
    impl rpc::Rpc for NoRpc {
        fn call(&self, _: &str, _: &Value) -> Result<Value> {
            anyhow::bail!("invalid public candidate must not reach RPC")
        }
    }
    #[test]
    fn invalid_public_job_companions_do_not_hold_the_cursor() -> Result<()> {
        let owner = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
        let manifest = crate::fifty_manifest::make_manifest(
            &json!({"name":"price","query_at":1_900_000_000,"sources":[{"url":"https://api.example.com/price","profile":"get-json/1","select":{"kind":"pointer","path":"/price"},"as":"json","stamp":null,"limit":4096}]}),
            owner,
            &"11".repeat(32),
        )?;
        let mut data = vec![0u8; 6172];
        data[9..41].copy_from_slice(&hex::decode(
            "e9fbf966ccdff764594a5e199e6aea0cc36034b46c8057cc3df88a088c20101a",
        )?);
        let state = state! {data:data,network:crate::governance::network_id("kaspa-mainnet").to_vec(),manifestHash:hex::decode(crate::fifty_manifest::hash(&manifest)?)?,queryAt:1_900_000_000_000i64,sourceCount:1i64,authorityKind:0i64,walletOwner:hex::decode(owner)?,callerId:vec![0u8;32]};
        let adapter = FiftyAdapter::embedded()?;
        let output =
            adapter
                .builder()?
                .genesis_output(crate::fifty::JOB, state, 101 * crate::fifty::KAS)?;
        let mut tx = Transaction::new(
            1,
            vec![TransactionInput::new(
                TransactionOutpoint::new(kaspa_consensus_core::Hash::from_bytes([7; 32]), 0),
                vec![],
                0,
                0,
            )],
            vec![output],
            0,
            SUBNETWORK_ID_NATIVE,
            0,
            crate::protocol::canonical(&manifest)?,
        );
        tx.populate_genesis_covenants(&[GenesisCovenantGroup::new(0, vec![0])])?;
        tx.finalize();
        assert_eq!(
            adapter.discover_jobs(&manifest, &tx, 1_000_000)?.len(),
            1,
            "fixture must be a genuine job with invalid missing pledge/token"
        );
        let chain = Chain::new(Arc::new(NoRpc), std::path::Path::new("/unused"));
        let store = Store::open(std::path::Path::new(":memory:"), None)?;
        let event = json!({"txid":tx.id().to_string(),"transaction":crate::wallet::native::rpc(&tx),"accepting_block":"33".repeat(32),"creation_daa_score":999_998,"acceptance_daa_score":1_000_000});
        assert!(chain.fifty_updates(&store, &[event])?.is_empty());
        Ok(())
    }
}
