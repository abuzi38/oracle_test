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
            same_utxo_entry(&current["utxoEntry"], &proof["utxoEntry"])
                && proof["utxoEntry"]["isCoinbase"] == false,
            "prepared input changed"
        );
    }
    Ok(())
}

// Legacy proofs omit the optional covenant ID; RPC serializes its absence as null.
// Compare temporary copies so frozen transactions and every other field stay exact.
fn same_utxo_entry(current: &Value, proof: &Value) -> bool {
    let (Some(current), Some(proof)) = (current.as_object(), proof.as_object()) else {
        return false;
    };
    let mut current = current.clone();
    let mut proof = proof.clone();
    current.entry("covenantId").or_insert(Value::Null);
    proof.entry("covenantId").or_insert(Value::Null);
    current == proof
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

/// Stop unsupported active configuration or unresolved old financial intent.
/// Historical journal records remain intact and are not interpreted as live funds.
pub fn ensure_v5_only(config: &crate::config::Config, store: &crate::storage::Store) -> Result<()> {
    let registration = &config.governance_registration;
    ensure!(
        registration.is_null() || registration["protocol"] == 5,
        "{}",
        LEGACY_RECOVERY
    );
    for row in store.wallet_transactions(Some(&["prepared", "submitted"]))? {
        ensure!(
            !legacy_financial_payload(&row["payload"]),
            "{}",
            LEGACY_RECOVERY
        );
    }
    Ok(())
}
pub const LEGACY_RECOVERY: &str = "unsupported stake/job profile; only V5 stake and Fifty2/Fifty3 jobs are supported; existing keys, journals and reservations are retained";
pub fn legacy_financial_payload(payload: &Value) -> bool {
    let unsupported_operation = |value: &Value| {
        value.as_str().is_some_and(|op| {
            op.starts_with("attested-") || matches!(op, "job-create" | "job-refund")
        })
    };
    let old_profile = |value: &Value| {
        value
            .as_str()
            .is_some_and(|_| !crate::fifty_manifest::is_supported(value))
    };
    let has_fifty = payload["fifty_activation_request"].is_object()
        || payload["fifty_receipt_request"].is_object()
        || payload["fifty_origin"].is_object()
        || payload["next_states"]
            .as_array()
            .is_some_and(|states| states.iter().any(|state| state[1] == crate::fifty::JOB));
    has_fifty && !fifty_payload_supported(payload)
        || unsupported_operation(&payload["operation"])
        || unsupported_operation(&payload["stake_operation"])
        || unsupported_operation(&payload["stake_request"]["operation"])
        || payload["stake_state"].is_object() && payload["stake_state"]["protocol"] != 5
        || payload["stake_request"]["stake"].is_object()
            && payload["stake_request"]["stake"]["protocol"] != 5
        || old_profile(&payload["profile"])
        || old_profile(&payload["manifest"]["profile"])
        || old_profile(&payload["internal_state"]["manifest"]["profile"])
        || payload["envelope"].is_object()
        || payload["fifty_origin"].is_object() && payload["stake_state"]["protocol"] != 5
}

/// Authenticate frozen Fifty evidence against the actual pinned output scripts.
/// Labels alone cannot authorize an old signed covenant transaction for replay.
pub fn fifty_payload_supported(payload: &Value) -> bool {
    let validate = || -> Result<()> {
        let tx: kaspa_consensus_core::tx::Transaction =
            crate::chain::rpc::to_native_transaction(&payload["transaction"])?.try_into()?;
        let states: Vec<(u32, String, crate::covenant_common::State)> =
            serde_json::from_value(payload["next_states"].clone())?;
        let mut source_job = None;
        for field in ["fifty_activation_request", "fifty_receipt_request"] {
            if payload[field].is_object() {
                source_job = Some(serde_json::from_value::<crate::fifty::ChainCell>(
                    payload[field]["job"].clone(),
                )?);
                break;
            }
        }
        let source_job = match source_job {
            Some(job) => job,
            None => {
                let (index, actor, state) = states
                    .iter()
                    .find(|(_, actor, _)| actor == crate::fifty::JOB)
                    .context("Fifty job state proof missing")?;
                crate::fifty::ChainCell::from_tx(&tx, *index, 0, actor.clone(), state.clone())?
            }
        };
        let adapter = crate::fifty::adapter_for_cell(&source_job)?;
        let profile = if adapter.uses_server_clock() {
            crate::fifty_manifest::PROFILE_V3
        } else {
            crate::fifty_manifest::PROFILE_V2
        };
        for label in [
            &payload["profile"],
            &payload["manifest"]["profile"],
            &payload["internal_state"]["manifest"]["profile"],
        ] {
            if label.is_string() {
                ensure!(label == profile, "Fifty profile label differs from script");
            }
        }
        let mut job_proved = false;
        for field in ["fifty_activation_request", "fifty_receipt_request"] {
            if !payload[field].is_null() {
                let job: crate::fifty::ChainCell =
                    serde_json::from_value(payload[field]["job"].clone())?;
                adapter.validate_job(&job)?;
                job_proved = true;
            }
        }
        ensure!(!states.is_empty(), "Fifty output state proof missing");
        if payload["fifty_activation_request"].is_object() {
            let request: crate::fifty::ActivationRequest =
                serde_json::from_value(payload["fifty_activation_request"].clone())?;
            ensure!(
                tx.inputs
                    .first()
                    .is_some_and(|input| input.previous_outpoint == request.job.outpoint),
                "activation job input differs"
            );
        }
        let expected_indices: BTreeSet<u32> = tx
            .outputs
            .iter()
            .enumerate()
            .filter(|(_, output)| output.covenant.is_some())
            .map(|(index, _)| index as u32)
            .collect();
        let mut proved_indices = BTreeSet::new();
        let builder = adapter.builder()?;
        for (index, actor, state) in states {
            ensure!(
                expected_indices.contains(&index) && proved_indices.insert(index),
                "Fifty state index missing, duplicate or not covenant-bound"
            );
            let output = tx
                .outputs
                .get(index as usize)
                .context("Fifty output missing")?;
            let expected = builder.genesis_output(actor.as_str(), state.clone(), output.value)?;
            ensure!(
                expected.script_public_key == output.script_public_key,
                "Fifty output profile differs"
            );
            if actor == crate::fifty::JOB {
                let cell = crate::fifty::ChainCell::from_tx(&tx, index, 0, actor, state)?;
                adapter.validate_job(&cell)?;
                job_proved = true;
            }
        }
        ensure!(
            proved_indices == expected_indices,
            "Fifty covenant output proof omitted"
        );
        ensure!(job_proved, "Fifty2 job proof missing");
        Ok(())
    };
    validate().is_ok()
}
