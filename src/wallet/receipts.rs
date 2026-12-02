//! Explicit owner recovery of journal-discovered receipt carriers. No automatic
//! reclaim is performed by stake withdrawal or the worker.
use super::{Wallet, operator, stake, state::WalletState, submission};
use crate::{
    attested,
    chain::Chain,
    config::{Config, uint},
    storage::Store,
};
use anyhow::{Context, Result, ensure};
use argent_runtime::ArtifactValue;
use num_traits::ToPrimitive;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) fn fee_rate(chain: &Chain) -> Result<u64> {
    let estimate = chain.rpc.call("getFeeEstimate", &json!({}))?;
    let raw = &estimate["estimate"]["priorityBucket"]["feerate"];
    ensure!(raw.is_string() || raw.is_number(), "fee estimate missing");
    let rate = crate::protocol::decimal(raw.as_str().unwrap_or(&raw.to_string()))?;
    ensure!(
        rate > num_rational::BigRational::from_integer(0.into()),
        "invalid fee rate"
    );
    (rate * num_rational::BigRational::from_integer(1000.into()))
        .ceil()
        .to_integer()
        .to_u64()
        .context("fee rate overflow")
}

fn bytes<const N: usize>(state: &attested::State, name: &str) -> Result<[u8; N]> {
    match state.get(name) {
        Some(ArtifactValue::Bytes(v)) => v
            .as_slice()
            .try_into()
            .map_err(|_| anyhow::anyhow!("receipt field width differs: {name}")),
        _ => anyhow::bail!("receipt field missing: {name}"),
    }
}
/// Extract only immutable public contract claims; the caller must validate
/// their canonical script/CID and obtain current independent RPC proofs.
pub(crate) fn from_fifty(payload: &Value, state: &attested::State) -> Result<Value> {
    ensure!(
        state.get("receipt") == Some(&ArtifactValue::Bool(true)),
        "not a receipt"
    );
    if let Some(ArtifactValue::Int(genesis)) = state.get("genesisAtoms") {
        let origin: crate::fifty::Origin =
            serde_json::from_value(payload["fifty_origin"]["stake_origin"].clone())?;
        return Ok(
            json!({"state":state,"stake_identity":{"protocol":5,"network_id":hex::encode(bytes::<32>(state,"network")?),"node_key":hex::encode(bytes::<32>(state,"nodeKey")?),"amount_raw":u64::from_le_bytes(bytes(state,"totalAtoms")?).to_string(),"birth_daa":u64::from_le_bytes(bytes(state,"birthDaa")?).to_string(),"genesis_atoms":u64::try_from(*genesis)?.to_string(),"genesis_author":{"transactionId":origin.transaction_id.to_string(),"index":origin.index}}}),
        );
    }
    let amount = match state.get("lockedAtoms") {
        Some(ArtifactValue::Int(n)) => u64::try_from(*n)?,
        _ => anyhow::bail!("receipt amount missing"),
    };
    let origin: crate::fifty::Origin =
        serde_json::from_value(payload["fifty_origin"]["stake_origin"].clone())?;
    let stake = attested::StakeState {
        node: bytes(state, "nodeKey")?,
        network: bytes(state, "network")?,
        amount_atoms: amount,
        origin_author: attested::Outpoint::from_native(origin),
        birth_daa: u64::from_le_bytes(bytes(state, "birthDaa")?),
    };
    Ok(
        json!({"stake":stake,"job_id":hex::encode(bytes::<32>(state,"jobId")?),"answer_hash":hex::encode(bytes::<32>(state,"answerHash")?),"round":u64::from_le_bytes(bytes(state,"round")?).to_string()}),
    )
}

pub fn validate_v5_reclaim(request: &Value, node: &str) -> Result<()> {
    let identity = crate::stake_v5::builder::stake_from_descriptor(&request["stake"])?;
    ensure!(
        hex::encode(identity.node) == node
            && identity.network == crate::governance::network_id("kaspa-mainnet")
            && identity.birth_daa > 0,
        "v5 receipt owner/network/birth differs"
    );
    let state: attested::State = serde_json::from_value(request["receipt"]["state"].clone())?;
    let mut expected = identity.to_state()?;
    expected.insert("receipt".into(), ArtifactValue::Bool(true));
    for (name, width) in [("jobId", 32), ("answerHash", 32), ("round", 8)] {
        let value = state.get(name).context("receipt state missing")?;
        ensure!(
            matches!(value,ArtifactValue::Bytes(v) if v.len()==width),
            "v5 receipt field differs"
        );
        expected.insert(name.into(), value.clone());
    }
    ensure!(
        expected == state,
        "v5 receipt state differs from immutable identity"
    );
    let (_, entry) = super::native::entry(&request["receipt"]["utxo"])
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    ensure!(
        !entry.is_coinbase
            && entry.block_daa_score > 0
            && entry.amount == crate::stake_v5::RECEIPT_CARRIER,
        "v5 receipt carrier differs"
    );
    let artifacts = crate::stake_v5::artifacts()?;
    let builder = artifacts.builder()?;
    ensure!(
        entry.covenant_id.map(|h| h.as_bytes())
            == Some(crate::stake_v5::builder::canonical_stake_id(
                &builder, &identity
            )?),
        "v5 receipt canonical origin differs"
    );
    let output = builder.genesis_output(crate::stake_v5::STAKE_ACTOR, state, entry.amount)?;
    ensure!(
        output.script_public_key == entry.script_public_key,
        "v5 receipt program differs"
    );
    Ok(())
}

fn request_for(node: &str, receipt: &Value) -> Value {
    let mut request = json!({"node_key":node,"network_id":hex::encode(crate::governance::network_id("kaspa-mainnet")),"receipt":receipt});
    if receipt["stake_identity"]["protocol"] == 5 {
        request["stake"] = receipt["stake_identity"].clone();
        request["receipt"]
            .as_object_mut()
            .unwrap()
            .remove("stake_identity");
        request["operation"] = json!("stake-v5-reclaim");
    } else {
        request["operation"] = json!("attested-reclaim");
    }
    request
}

fn live(chain: &Chain, store: &Store, node: &str) -> Result<Vec<Value>> {
    chain.state()?;
    let mut hints = BTreeMap::new();
    let mut evidence = store.fifty_evidence()?;
    evidence.extend(
        store
            .wallet_transactions(None)?
            .into_iter()
            .map(|row| row["payload"].clone()),
    );
    for payload in &evidence {
        if payload["envelope"].is_object() {
            let request = json!({"network_id":hex::encode(crate::governance::network_id("kaspa-mainnet")),"receipt":{"envelope":payload["envelope"],"utxo":{}}});
            if let Ok((stake, state)) = attested::builder::reclaim_state(
                &request,
                hex::decode(node)?
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("invalid node"))?,
            ) {
                let builder = attested::artifacts()?;
                let output = builder.builder()?.genesis_output(
                    attested::STAKE_ACTOR,
                    state,
                    attested::RECEIPT_CARRIER,
                )?;
                let address = crate::chain::contracts::address(output.script_public_key.script())?;
                hints.insert(
                    (address, serde_json::to_string(&stake)?),
                    json!({"envelope":payload["envelope"],"stake_identity":stake}),
                );
            }
        }
        if payload["fifty_origin"].is_object() {
            let states: Vec<(u32, String, attested::State)> =
                serde_json::from_value(payload["next_states"].clone())?;
            for (_, actor, state) in states {
                if actor != attested::STAKE_ACTOR
                    || state.get("receipt") != Some(&ArtifactValue::Bool(true))
                {
                    continue;
                }
                let descriptor = from_fifty(payload, &state)?;
                if descriptor["stake_identity"]["protocol"] == 5 {
                    if descriptor["stake_identity"]["node_key"] != node {
                        continue;
                    }
                } else if descriptor["stake"]["node"] != serde_json::to_value(hex::decode(node)?)? {
                    continue;
                }
                let output = if descriptor["stake_identity"]["protocol"] == 5 {
                    crate::stake_v5::artifacts()?.builder()?.genesis_output(
                        crate::stake_v5::STAKE_ACTOR,
                        state,
                        crate::stake_v5::RECEIPT_CARRIER,
                    )?
                } else {
                    attested::artifacts()?.builder()?.genesis_output(
                        attested::STAKE_ACTOR,
                        state,
                        attested::RECEIPT_CARRIER,
                    )?
                };
                hints.insert(
                    (
                        crate::chain::contracts::address(output.script_public_key.script())?,
                        serde_json::to_string(&descriptor)?,
                    ),
                    descriptor,
                );
            }
        }
    }
    let mut found = BTreeMap::new();
    for ((address, _identity), mut descriptor) in hints {
        // Legacy descriptors retain no extra fields in the request boundary.
        if descriptor["stake_identity"]["protocol"] != 5
            && let Some(map) = descriptor.as_object_mut()
        {
            map.remove("stake_identity");
        }
        let rows = chain
            .rpc
            .call("getUtxosByAddresses", &json!({"addresses":[address]}))?;
        let entries = rows["entries"]
            .as_array()
            .context("receipt UTXOs missing")?;
        ensure!(entries.len() <= 10000, "receipt response exceeds bound");
        for entry in entries {
            let mut receipt = descriptor.clone();
            receipt["utxo"] = entry.clone();
            let request = request_for(node, &receipt);
            // Ignore unrelated outputs at the address. Canonical scripts,
            // origin, amount, carrier, owner and network remain mandatory.
            if operator::validate_request(
                chain,
                node,
                request["operation"].as_str().unwrap(),
                &request,
            )
            .is_err()
            {
                continue;
            }
            let id = format!(
                "{}:{}",
                entry["outpoint"]["transactionId"]
                    .as_str()
                    .context("receipt txid")?,
                uint(&entry["outpoint"]["index"])?
            );
            ensure!(
                found.insert(id, receipt).is_none(),
                "duplicate live receipt"
            );
        }
    }
    Ok(found.into_values().collect())
}

pub fn balance(chain: &Chain, store: &Store, wallet: &Wallet, config: &Config) -> Result<Value> {
    let state = WalletState::new(wallet)?;
    let receipts = live(chain, store, &state.node_key)?;
    let sum = (receipts.len() as u64)
        .checked_mul(attested::RECEIPT_CARRIER)
        .context("receipt balance overflow")?;
    Ok(
        json!({"node_key":state.node_key,"profile":"pinned-v4-and-v5-receipts-including-fifty-exact64","discovery":"local journal hints independently verified against current RPC; not a complete external history scan","receipt_count":receipts.len(),"receipt_carrier_sompi":sum.to_string(),"receipts":receipts,"reserved_inputs":store.reserved_inputs()?,"separate_kas_fee_funding_required":true,"max_fee_sompi":config.max_fee_sompi.to_string(),"fee_quote":"actual fee is calculated and ceiling-checked before explicit reclaim signing","reclaim_spends_answer_proof":true,"may_prevent_unpaid_reward":true,"broadcast":false}),
    )
}

/// Reclaim exactly the explicitly selected live proof. Each invocation submits
/// at most one transaction and preserves unresolved attempts across retries.
pub fn reclaim(
    chain: &Chain,
    store: &Store,
    wallet: &Wallet,
    config: &Config,
    id: &str,
) -> Result<Value> {
    let _lock = stake::operator_lock(wallet)?;
    let (txid, index) = id.split_once(':').context("receipt requires TXID:INDEX")?;
    crate::config::hex32(&json!(txid))?;
    let index: u32 = index.parse()?;
    ensure!(
        id == format!("{txid}:{index}"),
        "noncanonical receipt identity"
    );
    let state = WalletState::new(wallet)?;
    let mut pending = vec![];
    for row in store.wallet_transactions(Some(&["prepared", "submitted"]))? {
        let p = &row["payload"];
        if p["receipt_reclaim"] == id
            && store
                .wallet_delivery(p["txid"].as_str().context("reclaim txid")?)?
                .is_none_or(|v| v["replacement_txid"].is_null())
        {
            pending.push(p.clone());
        }
    }
    ensure!(pending.len() <= 1, "multiple pending receipt reclaims");
    if let Some(old) = pending.first()
        && (chain.is_confirmed(old)? || chain.is_in_mempool(old).unwrap_or(false))
    {
        return submission::submit_once(chain, store, old, config.max_fee_sompi);
    }
    let receipt = live(chain, store, &state.node_key)?
        .into_iter()
        .find(|r| {
            r["utxo"]["outpoint"]["transactionId"] == txid
                && r["utxo"]["outpoint"]["index"] == index
        })
        .context("selected canonical owned receipt is not live or not journal-discovered")?;
    let mut request = request_for(&state.node_key, &receipt);
    let operation = request["operation"].as_str().unwrap().to_owned();
    request["fee_rate_milli"] = json!(fee_rate(chain)?.to_string());
    request["max_fee_sompi"] = json!(config.max_fee_sompi.to_string());
    if let Some(old) = pending.first() {
        request["funding_utxos"] = json!(
            old["input_utxos"]
                .as_array()
                .context("reclaim proofs")?
                .iter()
                .skip(1)
                .cloned()
                .collect::<Vec<_>>()
        );
        return stake::reuse(
            wallet,
            chain,
            store,
            &operation,
            request,
            old,
            config.max_fee_sompi,
        );
    }
    let excluded = store.reserved_inputs()?;
    ensure!(
        !excluded.contains(&(txid.to_owned(), index as i64)),
        "receipt reserved by an unresolved transaction"
    );
    let cash = stake::funding(state.current(chain, store, &excluded)?, &state.node_key)?;
    let mut prepared = stake::build_funded(
        wallet,
        chain,
        &operation,
        request,
        cash,
        config.max_funding_inputs,
    )?;
    prepared["receipt_reclaim"] = json!(id);
    store.save_wallet_transaction(&prepared, "prepared")?;
    submission::submit_once(chain, store, &prepared, config.max_fee_sompi)
}
