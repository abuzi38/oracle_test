//! Current pinned additive-stake job profile and terminal-anchor recovery.
use crate::fifty::{
    CALLER, ChainCell, FiftyAdapter, FundingInput, JOB, KAS, Origin, PreparedTransaction, Slot,
};
use anyhow::{Context, Result, ensure};
use argent_runtime::{EntryCall, TxContext, args};
use kaspa_consensus_core::tx::CovenantBinding;
use kaspa_txscript::script_builder::ScriptBuilder;
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AnchorReclaimRequest {
    pub job: ChainCell,
    pub job_origin: Origin,
    pub consumer: Option<ChainCell>,
    pub funding: FundingInput,
}
/// Immutable artifact verification and parsing run once per process. Each caller
/// receives its own adapter handle; transaction and chain state are never cached.
pub fn embedded() -> Result<FiftyAdapter> {
    static ADAPTER: std::sync::OnceLock<std::result::Result<FiftyAdapter, String>> =
        std::sync::OnceLock::new();
    cached_adapter(&ADAPTER, load_embedded)
}

fn cached_adapter(
    cache: &std::sync::OnceLock<std::result::Result<FiftyAdapter, String>>,
    initialize: impl FnOnce() -> Result<FiftyAdapter>,
) -> Result<FiftyAdapter> {
    cache
        .get_or_init(|| initialize().map_err(|error| format!("{error:#}")))
        .as_ref()
        .cloned()
        .map_err(|error| anyhow::anyhow!("{error}"))
}

fn load_embedded() -> Result<FiftyAdapter> {
    let raw: [&[u8]; 6] = [
        include_bytes!("../contracts/fifty-v2/artifacts/job/artifact.json"),
        include_bytes!("../contracts/stake-v5/build/artifact.json"),
        include_bytes!("../contracts/vendor/kcc20/upstream-token-artifact.json"),
        include_bytes!("../contracts/fifty-v2/artifacts/job/apps/JobPledge/artifact.json"),
        include_bytes!("../contracts/fifty-v2/artifacts/consumer/artifact.json"),
        include_bytes!("../contracts/fifty-v2/artifacts/reader/artifact.json"),
    ];
    use sha2::{Digest, Sha256};
    let pins = [
        "d02d3cc82ffc572ca8fa52de4d23c1193c9dc9d9a1aac86b2929da924815e6fd",
        "c91926f37be2415e14f9956379ec98fde9f60ab86d0817808415267701edbec9",
        "150957d0caf5b3524d1dba3d0520ad996585ac031ba10b2de795a55b52d5d432",
        "54db8600ea60076ed540d1dc3ec552716024fdeb4ce47a26d110dcdcfc748efb",
        "02732a1aa7269f3c11fdddb68c1ef5d568ea524bb986654feda9fa5216a7590d",
        "81595f903de08b68871bec23f9a1938475c39c99b20a029381d1ec9badf4b4d9",
    ];
    for (bytes, pin) in raw.iter().zip(pins) {
        ensure!(
            hex::encode(Sha256::digest(bytes)) == pin,
            "fifty-v2 artifact pin differs"
        );
    }
    FiftyAdapter::from_artifacts(
        raw.iter()
            .map(|b| serde_json::from_slice(b))
            .collect::<std::result::Result<_, _>>()?,
    )
}
/// Authorizes full terminal-anchor redemption; the historical accepted result
/// remains publicly auditable even though the live 1-KAS result output terminates.
pub fn prepare_anchor_reclaim(
    adapter: &FiftyAdapter,
    r: &AnchorReclaimRequest,
) -> Result<PreparedTransaction> {
    adapter.validate_job_origin(&r.job, &r.job_origin)?;
    let view = adapter.validate_job(&r.job)?;
    ensure!(
        view.phase >= 3 && r.job.utxo.amount == KAS,
        "closed job anchor required"
    );
    ensure!(
        r.funding.utxo.covenant_id.is_none(),
        "ordinary fee funding required"
    );
    let change = r
        .funding
        .utxo
        .amount
        .checked_sub(r.funding.fee)
        .filter(|n| *n >= 10_000)
        .context("insufficient separate anchor fee funding")?;
    let mut ctx = TxContext::new().actor_input(
        JOB,
        r.job.state.clone(),
        EntryCall::new("reclaim_anchor").args(args![
            r.job_origin.transaction_id.as_bytes().to_vec(),
            r.job_origin.index as i64,
            vec![0u8; 65]
        ]),
        r.job.outpoint,
        r.job.utxo.clone(),
        0,
    );
    let mut entries = vec![r.job.utxo.clone()];
    let mut states = vec![];
    let mut slots = vec![];
    let funding_index = if let Some(c) = &r.consumer {
        adapter.validate_cell(c)?;
        ensure!(c.actor == CALLER, "consumer actor");
        ctx = ctx
            .actor_input(
                CALLER,
                c.state.clone(),
                EntryCall::new("reclaim_anchor")
                    .args(args![r.job.id()?.as_bytes().to_vec(), vec![0u8; 65]]),
                c.outpoint,
                c.utxo.clone(),
                0,
            )
            .actor_output(
                CALLER,
                c.state.clone(),
                CovenantBinding::new(1, c.id()?),
                c.utxo
                    .amount
                    .checked_add(KAS)
                    .context("consumer amount overflow")?,
            );
        entries.push(c.utxo.clone());
        states.push((0, CALLER.into(), c.state.clone()));
        slots.push(Slot {
            input: 1,
            entry: "reclaim_anchor".into(),
        });
        2
    } else {
        let owner = match r.job.state.get("walletOwner") {
            Some(argent_runtime::ArtifactValue::Bytes(v)) => v.as_slice(),
            _ => anyhow::bail!("wallet owner missing"),
        };
        let node: [u8; 32] = owner.try_into().context("wallet owner width")?;
        ctx = ctx.output(crate::wallet::native::p2pk(&node), None, KAS);
        slots.push(Slot {
            input: 0,
            entry: "reclaim_anchor".into(),
        });
        1
    };
    ctx = ctx
        .input(
            r.funding.outpoint,
            r.funding.utxo.clone(),
            ScriptBuilder::new().add_data(&[0u8; 65])?.drain(),
            0,
        )
        .output(r.funding.change_script.clone(), None, change);
    entries.push(r.funding.utxo.clone());
    adapter.finish(ctx, entries, states, slots, funding_index)
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    #[test]
    fn artifact_initialization_failure_is_cached_and_propagated() {
        let cache = std::sync::OnceLock::new();
        let first = cached_adapter(&cache, || anyhow::bail!("fixture artifact pin differs"));
        assert_eq!(
            first.err().unwrap().to_string(),
            "fixture artifact pin differs"
        );
        let again = cached_adapter(&cache, || {
            panic!("failed artifacts must not be reinitialized")
        });
        assert_eq!(
            again.err().unwrap().to_string(),
            "fixture artifact pin differs"
        );
    }
}
