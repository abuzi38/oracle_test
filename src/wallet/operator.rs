//! Exact public input proofs shared by explicit and recovered operator submission.
use crate::{
    chain::{Chain, contracts::address},
    config::{hex32, text, uint},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
fn point(v: &Value) -> Result<(String, u64)> {
    let id = hex32(&v["transactionId"])?;
    let index = uint(&v["index"])?;
    ensure!(index <= u32::MAX as u64, "output index overflow");
    Ok((id.to_owned(), index))
}
fn input_points(prepared: &Value) -> Result<Vec<(String, u64)>> {
    let inputs = prepared["inputs"]
        .as_array()
        .context("prepared input identities required")?;
    let tx_inputs = prepared["transaction"]["inputs"]
        .as_array()
        .context("transaction inputs missing")?;
    ensure!(
        !inputs.is_empty() && inputs.len() == tx_inputs.len(),
        "invalid input count"
    );
    let mut seen = BTreeSet::new();
    let mut out = vec![];
    for (i, tx) in inputs.iter().zip(tx_inputs) {
        let p = (hex32(&i["txid"])?.to_owned(), uint(&i["index"])?);
        ensure!(
            p == point(&tx["previousOutpoint"])? && seen.insert(p.clone()),
            "input identity mismatch or duplicate"
        );
        out.push(p);
    }
    Ok(out)
}
pub fn attach_input_proofs(prepared: &mut Value, request: &Value) -> Result<()> {
    let points = input_points(prepared)?;
    let mut candidates = BTreeMap::new();
    for key in [
        "funding_utxos",
        "token_utxos",
        "registration_utxos",
        "genesis_utxos",
    ] {
        if let Some(rows) = request[key].as_array() {
            for row in rows {
                let p = point(&row["outpoint"])?;
                if let Some(old) = candidates.insert(p, row.clone()) {
                    ensure!(old == *row, "conflicting public input proofs");
                }
            }
        }
    }
    let mut extra = Vec::new();
    for row in [
        &request["stake"]["gate"],
        &request["stake"]["token"],
        &request["payment"]["utxo"],
        &request["payment_utxo"],
        &request["receipt"]["utxo"],
    ] {
        if !row.is_null() {
            extra.push(row);
        }
    }
    if let Some(rows) = prepared["input_utxos"].as_array() {
        extra.extend(rows);
    }
    for row in extra {
        let p = point(&row["outpoint"])?;
        if let Some(old) = candidates.insert(p, row.clone()) {
            ensure!(old == *row, "conflicting public input proofs");
        }
    }
    let mut proofs = vec![];
    let mut addresses = BTreeSet::new();
    for p in points {
        let row = candidates
            .get(&p)
            .context("actual input has no public UTXO proof")?;
        addresses.insert(address(&hex::decode(text(
            &row["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"],
        )?)?)?);
        proofs.push(row.clone());
    }
    prepared["input_utxos"] = json!(proofs);
    prepared["input_addresses"] = json!(addresses);
    Ok(())
}
pub fn validate_inputs(chain: &Chain, p: &Value) -> Result<()> {
    chain.state()?;
    let points = input_points(p)?;
    let proofs = p["input_utxos"]
        .as_array()
        .context("input proofs required")?;
    ensure!(proofs.len() == points.len(), "input proof count differs");
    let addresses = p["input_addresses"]
        .as_array()
        .context("input addresses required")?;
    let expected_addresses = proofs
        .iter()
        .map(|proof| {
            address(&hex::decode(text(
                &proof["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"],
            )?)?)
        })
        .collect::<Result<BTreeSet<_>>>()?;
    let provided_addresses = addresses
        .iter()
        .map(|a| Ok(text(a)?.to_owned()))
        .collect::<Result<BTreeSet<String>>>()?;
    ensure!(
        !addresses.is_empty()
            && provided_addresses.len() == addresses.len()
            && provided_addresses == expected_addresses,
        "input addresses differ from exact public proofs"
    );
    let response = chain
        .rpc
        .call("getUtxosByAddresses", &json!({"addresses":addresses}))?;
    let rows = response["entries"]
        .as_array()
        .context("UTXO response missing")?;
    ensure!(rows.len() <= 10000, "UTXO response exceeds bound");
    let mut live = BTreeMap::new();
    for row in rows {
        ensure!(
            live.insert(point(&row["outpoint"])?, row).is_none(),
            "duplicate live UTXO"
        );
    }
    for (point_expected, proof) in points.iter().zip(proofs) {
        ensure!(
            *point_expected == point(&proof["outpoint"])?,
            "input proof identity differs"
        );
        let current = live
            .get(point_expected)
            .context("prepared input no longer live")?;
        ensure!(
            current["utxoEntry"] == proof["utxoEntry"] && proof["utxoEntry"]["isCoinbase"] == false,
            "prepared input changed"
        );
    }
    Ok(())
}

/// Reject a substituted registration program before the wallet signs or locks tokens.
/// Direct UTXO verification remains mandatory again immediately before submission.
pub fn validate_request(
    _chain: &Chain,
    node_key: &str,
    operation: &str,
    request: &Value,
) -> Result<()> {
    ensure!(request["node_key"] == node_key, "operator key mismatch");
    match operation {
        "send-kas" | "send-token" => {}
        "stake-v5-register"
        | "stake-v5-topup"
        | "stake-v5-withdraw-partial"
        | "stake-v5-withdraw"
        | "stake-v5-reclaim" => {
            ensure!(
                request["network_id"]
                    == hex::encode(crate::governance::network_id("kaspa-mainnet")),
                "stake-v5 network differs"
            );
            ensure!(
                request.get("redeem_script_hex").is_none() && request.get("answer_hash").is_none(),
                "stake programs are reconstructed internally"
            );
            crate::stake_v5::artifacts()?;
            if operation == "stake-v5-reclaim" {
                super::receipts::validate_v5_reclaim(request, node_key)?;
            }
            if operation == "stake-v5-register" {
                ensure!(
                    (1..=i64::MAX as u64)
                        .contains(&crate::protocol::money(&request["amount_raw"])?),
                    "positive bounded stake quantity required"
                );
            } else {
                let stake = crate::stake_v5::builder::stake_from_descriptor(&request["stake"])?;
                ensure!(
                    hex::encode(stake.node) == node_key
                        && hex::encode(stake.network) == request["network_id"],
                    "stake-v5 owner/network differs"
                );
            }
        }
        "attested-register" | "attested-answer" | "attested-withdraw" | "attested-claim"
        | "attested-reclaim" => {
            crate::attested::artifacts()?;
            ensure!(
                request.get("redeem_script_hex").is_none() && request.get("answer_hash").is_none(),
                "attested programs are reconstructed internally"
            );
            if operation == "attested-register" {
                ensure!(
                    crate::protocol::money(&request["amount_raw"])? >= crate::attested::MIN_STAKE,
                    "stake amount below minimum"
                );
            }
            if operation == "attested-reclaim" {
                crate::attested::builder::validate_reclaim(
                    request,
                    hex::decode(node_key)?
                        .try_into()
                        .map_err(|_| anyhow::anyhow!("invalid node key"))?,
                )?;
            }

            ensure!(
                request["network_id"]
                    == hex::encode(crate::governance::network_id("kaspa-mainnet")),
                "attested network differs"
            );
            if ["attested-answer", "attested-claim", "attested-withdraw"].contains(&operation) {
                let stake = crate::attested::builder::stake_from_descriptor(&request["stake"])?;
                ensure!(
                    hex::encode(stake.node) == node_key
                        && hex::encode(stake.network) == request["network_id"],
                    "stake node or network differs"
                );
            }
        }
        "job-create" => {
            crate::protocol::validate(&request["manifest"])?;
            crate::job_builder::validate_payment(&request["manifest"])?;
            ensure!(
                request["manifest"]["owner"] == node_key,
                "job creator key differs"
            );
        }
        "job-refund" => {
            let manifest = &request["record"]["internal_state"]["manifest"];
            crate::protocol::validate(manifest)?;
            crate::job_builder::validate_payment(manifest)?;
            ensure!(manifest["owner"] == node_key, "refund creator key differs");
        }
        _ => anyhow::bail!("unsupported operator operation"),
    }
    Ok(())
}

/// Validate immutable identity, conservation, measured mainnet mass and all scripts.
/// `validate_inputs` must still prove the same inputs against current consensus.
pub fn validate_prepared(prepared: &Value) -> Result<()> {
    input_points(prepared)?;
    super::native::verify_prepared(prepared)
        .map_err(|_| anyhow::anyhow!("frozen transaction validation failed"))
}
