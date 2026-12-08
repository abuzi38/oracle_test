//! Accepted transaction traversal; pinned state construction is an explicit pure interface.
mod companions;
mod witness;
use crate::transactions::fifty::{
    ChainCell, FiftyAdapter, JobCandidates, Origin, Phase0Evidence, initial_job_candidates,
    match_job_candidate, successor_job_candidates,
};
use anyhow::Result;
pub(crate) use companions::discover_job_companions;
use kaspa_consensus_core::tx::{Transaction, TransactionOutpoint};
use kaspa_txscript::deserialize_i64;
use std::collections::HashSet;
use witness::{journal_pushes, script_pushes};

pub(crate) fn discover_jobs(
    adapter: &FiftyAdapter,
    manifest: &serde_json::Value,
    tx: &Transaction,
    daa: u64,
) -> Result<Vec<(ChainCell, Origin)>> {
    if crate::fifty_manifest::validate(manifest).is_err()
        || adapter.validate_manifest(manifest).is_err()
    {
        return Ok(vec![]);
    }
    let candidates: JobCandidates = initial_job_candidates(manifest)?;
    let Some((transport_manifest, caller_id)) = parse_manifest_payload(&tx.payload)? else {
        return Ok(vec![]);
    };
    if transport_manifest != *manifest {
        return Ok(vec![]);
    }
    let mut candidates = candidates.with_caller(caller_id);
    // Parse once per input and retain original journal dedup/candidate order.
    let mut origins = HashSet::new();
    for input in &tx.inputs {
        candidates.append_initial_journals(journal_pushes(&input.signature_script))?;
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
        for candidate_index in 0..candidates.len() {
            let Ok(Some((cell, phase))) =
                match_job_candidate(adapter, &candidates, tx, i as u32, daa, candidate_index)
            else {
                continue;
            };
            let origin = if phase == 0 {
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
                    .find(|origin| adapter.validate_job_origin(&cell, origin).is_ok())
                else {
                    continue;
                };
                *origin
            };
            if adapter.validate_job_origin(&cell, &origin).is_err() {
                continue;
            }
            found.push((cell, origin));
            break;
        }
    }
    Ok(found)
}

pub(crate) fn derive_job_successor(
    adapter: &FiftyAdapter,
    previous: &ChainCell,
    tx: &Transaction,
    daa: u64,
) -> Result<Option<ChainCell>> {
    let view = adapter.validate_job(previous)?;
    let Some(input) = tx
        .inputs
        .iter()
        .find(|i| i.previous_outpoint == previous.outpoint)
    else {
        return Ok(None);
    };
    let mut candidates =
        successor_job_candidates(previous, journal_pushes(&input.signature_script));
    let pushes = script_pushes(&input.signature_script).unwrap_or_default();
    let evidence = Phase0Evidence::new(
        tx.outputs
            .get(1)
            .and_then(|o| o.covenant)
            .map(|p| p.covenant_id),
        pushes
            .get(3)
            .filter(|p| p.len() == 32)
            .and_then(|p| p.as_slice().try_into().ok()),
    );
    candidates.append_successor_hints(previous, &view, pushes, evidence)?;
    for (i, o) in tx.outputs.iter().enumerate() {
        if o.covenant.map(|b| b.covenant_id) != Some(previous.id()?) {
            continue;
        }
        for candidate_index in 0..candidates.len() {
            if let Some((cell, _)) =
                match_job_candidate(adapter, &candidates, tx, i as u32, daa, candidate_index)?
            {
                return Ok(Some(cell));
            }
        }
    }
    Ok(None)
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
