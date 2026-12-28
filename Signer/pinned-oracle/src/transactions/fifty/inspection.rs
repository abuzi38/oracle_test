//! Opaque reconstruction hints; a program match alone never proves chain acceptance.
mod companions;
mod origin;
use super::{
    ChainCell, FiftyAdapter, JOB, JobView, NodeTree, State, bytes, context, hash, initial_data,
    integer, median, record_leaf,
};
use anyhow::{Context, Result};
use argent_runtime::{ArtifactValue, state};
pub(crate) use companions::reconstruct_companion_cells;
use kaspa_consensus_core::{Hash, tx::Transaction};
use std::collections::HashSet;

pub(crate) struct JobCandidates {
    states: Vec<State>,
    journals: HashSet<Vec<u8>>,
}
/// Only public output/witness hints. Neither field authorizes a transition.
pub(crate) struct Phase0Evidence {
    activation_pledge: Option<Hash>,
    finalize_pledge: Option<[u8; 32]>,
}
impl Phase0Evidence {
    pub(crate) fn new(activation_pledge: Option<Hash>, finalize_pledge: Option<[u8; 32]>) -> Self {
        Self {
            activation_pledge,
            finalize_pledge,
        }
    }
}

pub(crate) fn initial_job_candidates(manifest: &serde_json::Value) -> Result<JobCandidates> {
    let raw = crate::protocol::canonical(manifest)?;
    let owner = hex::decode(manifest["owner"].as_str().context("manifest owner")?)?;
    let query = manifest["query_at"]
        .as_i64()
        .context("query_at")?
        .checked_mul(1000)
        .context("query_at overflow")?;
    let n = manifest["sources"].as_array().context("sources")?.len() as i64;
    let network = crate::governance::network_id("kaspa-mainnet").to_vec();
    let mut base = state! {
        data: initial_data(),
        network: network,
        manifestHash: hash(&raw).to_vec(),
        queryAt: query,
        sourceCount: n,
        authorityKind: 0i64,
        walletOwner: owner,
        callerId: vec![0;32]
    };
    if manifest["profile"] == crate::fifty_manifest::PROFILE_V4 {
        base.insert(
            "rewardSompi".into(),
            ArtifactValue::Int(crate::fifty_manifest::reward_sompi(manifest)? as i64),
        );
    }
    Ok(JobCandidates {
        states: vec![base],
        journals: HashSet::new(),
    })
}
pub(crate) fn successor_job_candidates(
    previous: &ChainCell,
    journal_hints: Vec<Vec<u8>>,
) -> JobCandidates {
    let mut candidates = vec![previous.state.clone()];
    for d in journal_hints {
        let mut state = previous.state.clone();
        state.insert("data".into(), ArtifactValue::Bytes(d));
        candidates.push(state);
    }
    JobCandidates {
        states: candidates,
        journals: HashSet::new(),
    }
}
impl JobCandidates {
    pub(crate) fn len(&self) -> usize {
        self.states.len()
    }
    pub(crate) fn with_caller(mut self, caller_id: Option<[u8; 32]>) -> Self {
        if let Some(id) = caller_id {
            for state in &mut self.states {
                state.insert("authorityKind".into(), ArtifactValue::Int(1));
                state.insert("callerId".into(), ArtifactValue::Bytes(id.to_vec()));
            }
        }
        self.journals = HashSet::from([initial_data()]);
        self
    }
    pub(crate) fn append_initial_journals(&mut self, journal_hints: Vec<Vec<u8>>) -> Result<()> {
        for journal in journal_hints {
            if self.journals.insert(journal.clone()) {
                let mut state = self
                    .states
                    .first()
                    .context("Fifty initial candidate missing")?
                    .clone();
                state.insert("data".into(), ArtifactValue::Bytes(journal));
                self.states.push(state);
            }
        }
        Ok(())
    }
    pub(crate) fn append_successor_hints(
        &mut self,
        previous: &ChainCell,
        view: &JobView,
        pushes: Vec<Vec<u8>>,
        evidence: Phase0Evidence,
    ) -> Result<()> {
        let candidates = &mut self.states;
        // Admission's original 121-byte record is a public explicit ABI argument.
        for record in pushes.into_iter().filter(|p| p.len() == 121) {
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
            && let Some(pledge) = evidence.activation_pledge
        {
            for phase in [1u8, 3u8] {
                let mut d = bytes(&previous.state, "data")?.to_vec();
                d[0] = phase;
                d[41..49].copy_from_slice(&integer(i64::try_from(previous.utxo.block_daa_score)?)?);
                d[49..81].copy_from_slice(&pledge.as_bytes());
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
        if view.phase == 0
            && previous.utxo.block_daa_score > 0
            && let Some(pledge_id) = evidence.finalize_pledge
        {
            let mut d = bytes(&previous.state, "data")?.to_vec();
            d[0] = 3;
            d[41..49].copy_from_slice(&integer(i64::try_from(previous.utxo.block_daa_score)?)?);
            d[49..81].copy_from_slice(&pledge_id);
            let mut state = previous.state.clone();
            state.insert("data".into(), ArtifactValue::Bytes(d));
            candidates.push(state);
        }
        if view.phase < 3 {
            let mut d = bytes(&previous.state, "data")?.to_vec();
            d[0] = if view.count == 0 { 3 } else { 4 };
            let mut state = previous.state.clone();
            state.insert("data".into(), ArtifactValue::Bytes(d));
            candidates.push(state);
        }
        Ok(())
    }
}
/// Callers choose their existing error policy: initial discovery skips malformed
/// output candidates; successor derivation propagates their decoding failure.
pub(crate) fn match_job_candidate(
    adapter: &FiftyAdapter,
    candidates: &JobCandidates,
    tx: &Transaction,
    index: u32,
    daa: u64,
    candidate_index: usize,
) -> Result<Option<(ChainCell, u8)>> {
    let state = candidates
        .states
        .get(candidate_index)
        .context("Fifty candidate index missing")?;
    let cell = ChainCell::from_tx(tx, index, daa, JOB, state.clone())?;
    let Ok(view) = adapter.validate_job(&cell) else {
        return Ok(None);
    };
    Ok(Some((cell, view.phase)))
}
