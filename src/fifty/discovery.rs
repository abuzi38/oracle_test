use super::*;
impl FiftyAdapter {
    /// Reconstruct public wallet or covenant authority jobs from their canonical manifest and
    /// authenticate the resulting program against the actual chain script hash.
    pub fn discover_jobs(
        &self,
        manifest: &serde_json::Value,
        tx: &Transaction,
        daa: u64,
    ) -> Result<Vec<(ChainCell, Origin)>> {
        if crate::fifty_manifest::validate(manifest).is_err() {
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
        let base = state! {data:initial_data(),network:network,manifestHash:hash(&raw).to_vec(),queryAt:query,sourceCount:n,authorityKind:0i64,walletOwner:owner,callerId:vec![0;32]};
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
        let mut found = vec![];
        for (i, o) in tx.outputs.iter().enumerate() {
            if o.covenant.is_none() {
                continue;
            }
            let mut candidates = vec![base.clone()];
            // Runtime witnesses include the exact successor's 6172-byte data field.
            for input in &tx.inputs {
                for d in journal_pushes(&input.signature_script) {
                    let mut s = base.clone();
                    s.insert("data".into(), ArtifactValue::Bytes(d));
                    candidates.push(s);
                }
            }
            for state in candidates {
                let Ok(cell) = ChainCell::from_tx(tx, i as u32, daa, JOB, state) else {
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
                    let mut canonical = tx.clone();
                    canonical.outputs[i].covenant = None;
                    if canonical
                        .populate_genesis_covenants(&[
                            kaspa_consensus_core::tx::GenesisCovenantGroup::new(
                                binding.authorizing_input,
                                vec![i as u32],
                            ),
                        ])
                        .is_err()
                    {
                        continue;
                    }
                    if canonical.outputs[i].covenant != o.covenant {
                        continue;
                    }
                    input.previous_outpoint
                } else {
                    let mut origin = None;
                    for input in &tx.inputs {
                        let pushes = script_pushes(&input.signature_script).unwrap_or_default();
                        if let Some(p) = pushes.first()
                            && p.len() == 32
                        {
                            let idx = pushes
                                .get(1)
                                .and_then(|b| deserialize_i64(b, false).ok())
                                .unwrap_or(0);
                            if (0..=u32::MAX as i64).contains(&idx) {
                                origin = Some(TransactionOutpoint::new(
                                    kaspa_consensus_core::Hash::from_bytes(
                                        p.as_slice().try_into()?,
                                    ),
                                    idx as u32,
                                ));
                                break;
                            }
                        }
                    }
                    let Some(origin) = origin else { continue };
                    origin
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
fn script_pushes(script: &[u8]) -> Result<Vec<Vec<u8>>> {
    let mut out = vec![];
    let mut p = 0;
    while p < script.len() {
        let op = script[p];
        p += 1;
        let n = match op {
            0 => {
                out.push(vec![]);
                continue;
            }
            1..=75 => op as usize,
            76 => {
                ensure!(p < script.len(), "pushdata1");
                let n = script[p] as usize;
                p += 1;
                n
            }
            77 => {
                ensure!(p + 2 <= script.len(), "pushdata2");
                let n = u16::from_le_bytes(script[p..p + 2].try_into()?) as usize;
                p += 2;
                n
            }
            78 => {
                ensure!(p + 4 <= script.len(), "pushdata4");
                let n = u32::from_le_bytes(script[p..p + 4].try_into()?) as usize;
                p += 4;
                n
            }
            79 => {
                out.push(vec![129]);
                continue;
            }
            81..=96 => {
                out.push(vec![op - 80]);
                continue;
            }
            _ => continue,
        };
        ensure!(p + n <= script.len(), "push bounds");
        out.push(script[p..p + n].to_vec());
        p += n;
    }
    Ok(out)
}
fn journal_pushes(script: &[u8]) -> Vec<Vec<u8>> {
    let mut out = vec![];
    for p in script_pushes(script).unwrap_or_default() {
        if p.len() == 6172 {
            out.push(p);
        } else if p.len() > 6172 {
            for p in script_pushes(&p).unwrap_or_default() {
                if p.len() == 6172 {
                    out.push(p);
                }
            }
        }
    }
    out
}
impl FiftyAdapter {
    pub fn discover_job_companions(
        &self,
        job: &ChainCell,
        tx: &Transaction,
        daa: u64,
    ) -> Result<(ChainCell, ChainCell)> {
        let view = self.validate_job(job)?;
        ensure!(view.phase < 3, "closed job has no pledge");
        let ps = state! {authorityKind:int(&job.state,"authorityKind")?,walletOwner:bytes(&job.state,"walletOwner")?.to_vec(),callerId:bytes(&job.state,"callerId")?.to_vec(),tokenId:hex::decode(TOKEN)?,tokenTemplateHash:hex::decode(TEMPLATE)?,tokenPrefixLen:1i64,tokenSuffixLen:3885i64,tokenExtension:vec![0;32],tokenDecimals:8i64,boundJobId:if view.phase==0{vec![0;32]}else{job.id()?.as_bytes().to_vec()}};
        let pledge = ChainCell::from_tx(tx, 1, daa, PLEDGE, ps)?;
        self.validate_cell(&pledge)?;
        if view.phase > 0 {
            ensure!(
                bytes(&job.state, "data")?[49..81] == pledge.id()?.as_bytes(),
                "pledge binding"
            );
        }
        let ts = token_state(
            PLEDGE_ATOMS,
            pledge.utxo.script_public_key.script()[2..34].to_vec(),
            3,
        );
        let token = ChainCell::from_tx(tx, 2, daa, TOKEN_ACTOR, ts)?;
        self.validate_cell(&token)?;
        ensure!(token.id()?.to_string() == TOKEN, "pledge token id");
        Ok((pledge, token))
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
