//! Synthetic public inputs exercise signer policy without a wallet or signatures.
use super::*;
use crate::{
    chain::rpc::Rpc,
    fifty::{
        ActivationRequest, ChainCell, FundingInput, GenesisRequest, KAS, PLEDGE_ATOMS, TOKEN_ACTOR,
    },
    wallet::native,
};
use argent_runtime::{ArtifactValue, state};
use kaspa_consensus_core::tx::{TransactionOutpoint, UtxoEntry};
use serde_json::json;
use std::{path::Path, sync::Arc};

struct Consensus {
    median_time: u64,
    live_job: Value,
}
impl Rpc for Consensus {
    fn call(&self, method: &str, _: &Value) -> Result<Value> {
        match method {
            "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
            "getBlockDagInfo" => Ok(json!({
                "networkName":"kaspa-mainnet",
                "pastMedianTime":self.median_time,
                "virtualDaaScore":"2000000"
            })),
            "getUtxosByAddresses" => Ok(json!({"entries":[self.live_job]})),
            _ => anyhow::bail!("policy fixture must not call {method}"),
        }
    }
}

fn activation(query_at: u64) -> Result<(String, Value)> {
    // The generator's public X coordinate is a valid, synthetic wallet identity.
    let key = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
    let owner = hex::decode(key)?;
    let adapter = crate::fifty_v2::embedded()?;
    let manifest = crate::protocol::canonical(&json!({"query_at":query_at / 1000}))?;
    let token_state = state! {
        amount:PLEDGE_ATOMS,
        owner:owner.clone(),
        owner_scheme:0u8,
        borrow_scheme:0u8,
        borrow_guard:vec![0u8;32],
        extension_commitment:vec![0u8;32]
    };
    let token = ChainCell {
        actor: TOKEN_ACTOR.into(),
        state: token_state.clone(),
        outpoint: TransactionOutpoint::new("11".repeat(32).parse()?, 0),
        utxo: adapter.builder()?.covenant_utxo(
            TOKEN_ACTOR,
            token_state,
            KAS,
            100,
            false,
            Some(crate::chain::contracts::TOKEN_ID.parse()?),
        )?,
    };
    let funding = |point: &str| -> Result<FundingInput> {
        Ok(FundingInput {
            outpoint: TransactionOutpoint::new(point.repeat(32).parse()?, 0),
            utxo: UtxoEntry::new(400 * KAS, native::p2pk(&owner), 100, false, None),
            change_script: native::p2pk(&owner),
            fee: 1_000_000,
        })
    };
    let genesis_funding = funding("22")?;
    let job_origin = genesis_funding.outpoint;
    let prepared = adapter.prepare_genesis(&GenesisRequest {
        network: crate::governance::network_id("kaspa-mainnet"),
        manifest: manifest.clone(),
        query_at: i64::try_from(query_at)?,
        wallet_owner: owner.as_slice().try_into()?,
        caller_id: [0; 32],
        source_count: 1,
        token,
        funding: genesis_funding,
    })?;
    let cell = |index: usize| -> Result<ChainCell> {
        let (output, actor, state) = &prepared.next_states[index];
        ChainCell::from_tx(&prepared.transaction, *output, 1000, actor, state.clone())
    };
    let request = json!({
        "operation":"fifty-activate",
        "node_key":key,
        "max_fee_sompi":"10000000",
        "activation":ActivationRequest {
            job:cell(0)?,
            pledge:cell(1)?,
            token:cell(2)?,
            job_origin,
            consumer:None,
            manifest,
            funding:funding("33")?
        }
    });
    Ok((key.into(), request))
}

fn chain(request: &Value, median_time: u64) -> Result<Chain> {
    let activation: ActivationRequest = serde_json::from_value(request["activation"].clone())?;
    Ok(Chain::new(
        Arc::new(Consensus {
            median_time,
            live_job: native::fifty::proof(&activation.job.outpoint, &activation.job.utxo),
        }),
        Path::new("/unused"),
    ))
}

#[test]
fn activation_policy_waits_until_chain_median_strictly_exceeds_query_time() -> Result<()> {
    let query_at = crate::config::now() * 1000;
    for median_time in [query_at - 120_000, query_at] {
        let (key, mut request) = activation(query_at)?;
        let error = super::request(
            &chain(&request, median_time)?,
            &key,
            "fifty-activate",
            &mut request,
            10_000_000,
        )
        .expect_err("future or equal chain median must reject before signing");
        assert!(error.to_string().contains("consensus time"), "{error:#}");
    }
    let (key, mut request) = activation(query_at)?;
    super::request(
        &chain(&request, query_at + 1)?,
        &key,
        "fifty-activate",
        &mut request,
        10_000_000,
    )
}

#[test]
fn activation_policy_still_rejects_query_below_timestamp_domain() -> Result<()> {
    let query_at = crate::config::now() * 1000;
    let (key, mut request) = activation(query_at)?;
    let mut invalid: ActivationRequest = serde_json::from_value(request["activation"].clone())?;
    invalid
        .job
        .state
        .insert("queryAt".into(), ArtifactValue::Int(499_999_999_999));
    invalid.job.utxo.script_public_key = crate::fifty_v2::embedded()?
        .builder()?
        .genesis_output(
            invalid.job.actor.as_str(),
            invalid.job.state.clone(),
            invalid.job.utxo.amount,
        )?
        .script_public_key;
    request["activation"] = serde_json::to_value(invalid)?;
    let error = super::request(
        &chain(&request, query_at)?,
        &key,
        "fifty-activate",
        &mut request,
        10_000_000,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("source/query policy"),
        "{error:#}"
    );
    Ok(())
}
