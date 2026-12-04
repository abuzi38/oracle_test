use super::*;
mod companions;
mod witness;
use witness::{journal_pushes, script_pushes};
impl FiftyAdapter {
    /// Reconstruct public wallet or covenant authority jobs from their canonical manifest and
    /// authenticate the resulting program against the actual chain script hash.
    pub fn discover_jobs(
        &self,
        manifest: &serde_json::Value,
        tx: &Transaction,
        daa: u64,
    ) -> Result<Vec<(ChainCell, Origin)>> {
        if crate::fifty_manifest::validate(manifest).is_err()
            || self.validate_manifest(manifest).is_err()
        {
            return Ok(vec![]);
        }
        let raw = crate::protocol::canonical(manifest)?;
        let owner = hex::decode(manifest["owner"].as_str().context("manifest owner")?)?;
        let query = manifest["query_at"]
            .as_i64()
            .context("query_at")?
            .checked_mul(1000)
            .context("query_at overflow")?;
        let n = manifest["sources"].as_array().context("sources")?.len() as i64;
        let network = crate::governance::network_id("kaspa-mainnet").to_vec();
        let base = state! {
            data: initial_data(),
            network: network,
            manifestHash: hash(&raw).to_vec(),
            queryAt: query,
            sourceCount: n,
            authorityKind: 0i64,
            walletOwner: owner,
            callerId: vec![0;32]
        };
        let Some((transport_manifest, caller_id)) = parse_manifest_payload(&tx.payload)? else {
            return Ok(vec![]);
        };
        if transport_manifest != *manifest {
            return Ok(vec![]);
        }
        let mut base = base;
        if let Some(id) = caller_id {
            base.insert("authorityKind".into(), ArtifactValue::Int(1));
            base.insert("callerId".into(), ArtifactValue::Bytes(id.to_vec()));
        }
        // Witnesses are independent of the output under examination. Parse them
        // once, rather than once per covenant output, and ignore duplicate hints.
        let mut candidates = vec![base.clone()];
        let mut journals = HashSet::from([initial_data()]);
        let mut origins = HashSet::new();
        for input in &tx.inputs {
            for journal in journal_pushes(&input.signature_script) {
                if journals.insert(journal.clone()) {
                    let mut state = base.clone();
                    state.insert("data".into(), ArtifactValue::Bytes(journal));
                    candidates.push(state);
                }
            }
            let pushes = script_pushes(&input.signature_script).unwrap_or_default();
            if let (Some(author), Some(index)) = (pushes.first(), pushes.get(1))
                && author.len() == 32
                && let Ok(index) = deserialize_i64(index, false)
                && (0..=u32::MAX as i64).contains(&index)
            {
                origins.insert(TransactionOutpoint::new(
                    kaspa_consensus_core::Hash::from_bytes(author.as_slice().try_into()?),
                    index as u32,
                ));
            }
        }
        let mut found = vec![];
        for (i, o) in tx.outputs.iter().enumerate() {
            if o.covenant.is_none() {
                continue;
            }
            for state in &candidates {
                let Ok(cell) = ChainCell::from_tx(tx, i as u32, daa, JOB, state.clone()) else {
                    continue;
                };
                if self.validate_job(&cell).is_err() {
                    continue;
                }
                let origin = if bytes(&cell.state, "data")?[0] == 0 {
                    let Some(binding) = o.covenant else { continue };
                    let Some(input) = tx.inputs.get(binding.authorizing_input as usize) else {
                        continue;
                    };
                    let mut output = o.clone();
                    output.covenant = None;
                    let expected = kaspa_consensus_core::hashing::covenant_id::covenant_id(
                        input.previous_outpoint,
                        std::iter::once((i as u32, &output)),
                    );
                    if expected != binding.covenant_id {
                        continue;
                    }
                    input.previous_outpoint
                } else {
                    // Funding inputs may contain unrelated 32-byte pushes. Only
                    // a reconstructed matching CovenantID proves the job origin.
                    let Some(origin) = origins
                        .iter()
                        .find(|origin| self.validate_job_origin(&cell, origin).is_ok())
                    else {
                        continue;
                    };
                    *origin
                };
                if self.validate_job_origin(&cell, &origin).is_err() {
                    continue;
                }
                found.push((cell, origin));
                break;
            }
        }
        Ok(found)
    }
    pub fn derive_job_successor(
        &self,
        previous: &ChainCell,
        tx: &Transaction,
        daa: u64,
    ) -> Result<Option<ChainCell>> {
        let view = self.validate_job(previous)?;
        let Some(input) = tx
            .inputs
            .iter()
            .find(|i| i.previous_outpoint == previous.outpoint)
        else {
            return Ok(None);
        };
        let mut candidates = vec![previous.state.clone()];
        for d in journal_pushes(&input.signature_script) {
            let mut state = previous.state.clone();
            state.insert("data".into(), ArtifactValue::Bytes(d));
            candidates.push(state);
        }
        // Admission's original 121-byte record is a public explicit ABI argument.
        for record in script_pushes(&input.signature_script)
            .unwrap_or_default()
            .into_iter()
            .filter(|p| p.len() == 121)
        {
            if view.phase != 1 || view.count >= 50 {
                continue;
            }
            let mut records = view.records.clone();
            records.push(record.clone());
            let Ok(candidate) = median(&records) else {
                continue;
            };
            let mut tree = NodeTree::new();
            let ctx = context(
                &view.network,
                &previous.id()?.as_bytes(),
                &view.manifest_hash,
            );
            for r in &records {
                tree.insert(r[..32].try_into()?, record_leaf(&ctx, r));
            }
            let mut d = bytes(&previous.state, "data")?.to_vec();
            d[0] = if records.len() == 50 { 2 } else { 1 };
            d[1..9].copy_from_slice(&integer(records.len() as i64)?);
            d[9..41].copy_from_slice(&tree.root());
            d[81..122].copy_from_slice(&candidate);
            d[122 + view.count * 121..122 + (view.count + 1) * 121].copy_from_slice(&record);
            let mut state = previous.state.clone();
            state.insert("data".into(), ArtifactValue::Bytes(d));
            candidates.push(state);
        }
        if view.phase == 0
            && previous.utxo.block_daa_score > 0
            && let Some(pledge) = tx.outputs.get(1).and_then(|o| o.covenant)
        {
            for phase in [1u8, 3u8] {
                let mut d = bytes(&previous.state, "data")?.to_vec();
                d[0] = phase;
                d[41..49].copy_from_slice(&integer(i64::try_from(previous.utxo.block_daa_score)?)?);
                d[49..81].copy_from_slice(&pledge.covenant_id.as_bytes());
                let mut state = previous.state.clone();
                state.insert("data".into(), ArtifactValue::Bytes(d));
                candidates.push(state);
            }
        }
        // Direct phase-0 finalization consumes the pledge instead of emitting
        // its activation successor at output 1. The finalized journal still
        // records the root's original DAA birth and the actual pledge ID.
        // Both wallet and consumer closes pass that ID as finalize argument 3.
        // Treat witness data only as a candidate: validate_job below must match
        // the accepted successor's exact script hash and covenant identity.
        if view.phase == 0 && previous.utxo.block_daa_score > 0 {
            let pushes = script_pushes(&input.signature_script).unwrap_or_default();
            if let Some(pledge_id) = pushes.get(3).filter(|p| p.len() == 32) {
                let mut d = bytes(&previous.state, "data")?.to_vec();
                d[0] = 3;
                d[41..49].copy_from_slice(&integer(i64::try_from(previous.utxo.block_daa_score)?)?);
                d[49..81].copy_from_slice(pledge_id);
                let mut state = previous.state.clone();
                state.insert("data".into(), ArtifactValue::Bytes(d));
                candidates.push(state);
            }
        }
        if view.phase < 3 {
            let mut d = bytes(&previous.state, "data")?.to_vec();
            d[0] = if view.count == 0 { 3 } else { 4 };
            let mut state = previous.state.clone();
            state.insert("data".into(), ArtifactValue::Bytes(d));
            candidates.push(state);
        }
        for (i, o) in tx.outputs.iter().enumerate() {
            if o.covenant.map(|b| b.covenant_id) != Some(previous.id()?) {
                continue;
            }
            for state in &candidates {
                let c = ChainCell::from_tx(tx, i as u32, daa, JOB, state.clone())?;
                if self.validate_job(&c).is_ok() {
                    return Ok(Some(c));
                }
            }
        }
        Ok(None)
    }
}
impl FiftyAdapter {
    pub fn validate_job_origin(&self, job: &ChainCell, origin: &Origin) -> Result<()> {
        self.validate_job(job)?;
        let mut initial = job.state.clone();
        initial.insert("data".into(), ArtifactValue::Bytes(initial_data()));
        let output = self.builder()?.genesis_output(JOB, initial, 101 * KAS)?;
        let expected = kaspa_consensus_core::hashing::covenant_id::covenant_id(
            *origin,
            std::iter::once((0, &output)),
        );
        ensure!(expected == job.id()?, "job genesis origin mismatch");
        Ok(())
    }
}

/// The optional caller is transport metadata. Keeping it outside the hashed
/// manifest avoids a consumer-ID / expected-manifest-hash circular dependency.
pub fn parse_manifest_payload(
    payload: &[u8],
) -> Result<Option<(serde_json::Value, Option<[u8; 32]>)>> {
    if payload.len() > 8500 {
        return Ok(None);
    }
    let (manifest, caller) = if let Some(raw) = payload.strip_prefix(b"OR50\x01") {
        let Ok(envelope) = crate::protocol::loads(raw) else {
            return Ok(None);
        };
        if crate::protocol::fields(&envelope, &["manifest", "caller_id"], &[]).is_err()
            || crate::protocol::canonical(&envelope)? != raw
        {
            return Ok(None);
        }
        let Some(caller) = envelope["caller_id"]
            .as_str()
            .and_then(|s| hex::decode(s).ok())
            .and_then(|b| <[u8; 32]>::try_from(b).ok())
        else {
            return Ok(None);
        };
        if caller == [0; 32] {
            return Ok(None);
        }
        (envelope["manifest"].clone(), Some(caller))
    } else {
        let Ok(manifest) = crate::protocol::loads(payload) else {
            return Ok(None);
        };
        if crate::protocol::canonical(&manifest)? != payload {
            return Ok(None);
        }
        (manifest, None)
    };
    if crate::fifty_manifest::validate(&manifest).is_err() {
        return Ok(None);
    }
    Ok(Some((manifest, caller)))
}
