//! Actual pinned job scripts exercise the independent clock policy with public synthetic inputs only.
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

fn activation(query_at: u64, server_clock: bool) -> Result<(String, Value)> {
    // The generator's public X coordinate is a valid, synthetic wallet identity.
    let key = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
    let owner = hex::decode(key)?;
    let adapter = if server_clock {
        crate::fifty_v3::embedded()?
    } else {
        crate::fifty_v2::embedded()?
    };
    let manifest = crate::protocol::canonical(&json!({
        "profile":if server_clock { "oracle-fifty-atomic/3" } else { "oracle-fifty-atomic/2" },
        "network":"kaspa-mainnet", "name":"Synthetic clock policy", "owner":key,
        "nonce":"44".repeat(32), "query_at":query_at / 1000,
        "sources":[{"url":"https://api.example.com/value","profile":"get-json/1",
            "select":{"kind":"pointer","path":"/value"},"as":"json","stamp":null,"limit":4096}],
        "source_policy":"random-successful-source"
    }))?;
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

// Catches continuing to require MTP for a server-clock contract after its Unix
// request time has arrived. The requested timestamp and signed job stay exact.
#[test]
fn server_clock_due_activation_is_allowed_while_chain_median_lags() -> Result<()> {
    let query_at = crate::config::now() * 1000;
    let (key, mut request) = activation(query_at, true)?;
    super::request(
        &chain(&request, query_at - 120_000)?,
        &key,
        "fifty-activate",
        &mut request,
        10_000_000,
    )?;
    let activation: ActivationRequest = serde_json::from_value(request["activation"].clone())?;
    assert_eq!(
        activation.job.state.get("queryAt"),
        Some(&ArtifactValue::Int(query_at as i64))
    );
    Ok(())
}

// Catches trusting a requested/future RPC clock instead of the signer's own
// server clock. Even a chain median beyond this target cannot authorize /3.
#[test]
fn server_clock_future_activation_is_rejected_even_with_later_chain_median() -> Result<()> {
    let query_at = (crate::config::now() + 60) * 1000;
    let (key, mut request) = activation(query_at, true)?;
    request["server_time"] = json!(query_at + 60_000);
    let error = super::request(
        &chain(&request, query_at + 1)?,
        &key,
        "fifty-activate",
        &mut request,
        10_000_000,
    )
    .expect_err("future server-clock activation must reject before signing");
    assert!(error.to_string().contains("server time"), "{error:#}");
    Ok(())
}

// Catches applying the new trust model to an authenticated legacy script.
#[test]
fn legacy_clock_due_activation_still_requires_strict_chain_median() -> Result<()> {
    let query_at = crate::config::now() * 1000;
    let (key, mut request) = activation(query_at, false)?;
    let error = super::request(
        &chain(&request, query_at)?,
        &key,
        "fifty-activate",
        &mut request,
        10_000_000,
    )
    .expect_err("legacy timestamp CLTV remains locked at equal chain median");
    assert!(error.to_string().contains("consensus time"), "{error:#}");
    Ok(())
}
