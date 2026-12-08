//! Reconstruct pinned fifty-node contracts inside the protected wallet process.
use super::*;
use crate::fifty::{ActivationRequest, AdmissionRequest, ChainCell, FundingInput, ReceiptRequest};

fn owns(key: &str, stake: &ChainCell, funding: &FundingInput) -> anyhow::Result<()> {
    let node = hex::decode(key)?;
    anyhow::ensure!(
        stake.state.get("nodeKey") == Some(&argent_runtime::ArtifactValue::Bytes(node.clone())),
        "stake belongs to another wallet"
    );
    funding_owner(key, funding)
}
fn funding_owner(key: &str, funding: &FundingInput) -> anyhow::Result<()> {
    let node = hex::decode(key)?;
    anyhow::ensure!(
        funding.utxo.script_public_key == p2pk(&node)
            && funding.utxo.covenant_id.is_none()
            && !funding.utxo.is_coinbase
            && funding.change_script == p2pk(&node),
        "funding and change must belong to the signer"
    );
    Ok(())
}

pub(crate) fn proof(point: &TransactionOutpoint, entry: &UtxoEntry) -> Value {
    json!({
    "outpoint":{
    "transactionId":point.transaction_id.to_string(),
    "index":point.index
    },
    "utxoEntry":{
    "amount":entry.amount.to_string(),
    "scriptPublicKey":{
    "version":entry.script_public_key.version(),
    "scriptPublicKey":hex::encode(entry.script_public_key.script())
    },
    "blockDaaScore":entry.block_daa_score.to_string(),
    "isCoinbase":entry.is_coinbase,
    "covenantId":entry.covenant_id.map(|id| id.to_string())
    }
    })
}

fn extra_funding(request: &Value, key: &str) -> anyhow::Result<Vec<FundingInput>> {
    let extra: Vec<FundingInput> = match request.get("fifty_extra_funding") {
        None | Some(Value::Null) => vec![],
        Some(value) => serde_json::from_value(value.clone())?,
    };
    for input in &extra {
        funding_owner(key, input)?;
    }
    Ok(extra)
}

/// Independent identity and fixed-artifact validation before a key is used.
pub(crate) fn validate(request: &Value, key: &str) -> anyhow::Result<ChainCell> {
    anyhow::ensure!(request["node_key"] == key, "wallet identity differs");
    let job: ChainCell = serde_json::from_value(if request["operation"] == "fifty-activate" {
        request["activation"]["job"].clone()
    } else if request["operation"] == "fifty-admit" {
        request["admission"]["job"].clone()
    } else {
        request["receipt"]["job"].clone()
    })?;
    let adapter = crate::fifty::adapter_for_cell(&job)?;
    let extra = extra_funding(request, key)?;
    if request["operation"] == "fifty-activate" {
        let r: ActivationRequest = serde_json::from_value(request["activation"].clone())?;
        funding_owner(key, &r.funding)?;
        let view = adapter.validate_job(&r.job)?;
        anyhow::ensure!(
            view.network == crate::governance::network_id("kaspa-mainnet"),
            "fifty job network differs"
        );
        adapter.prepare_activation_funded(&r, &extra)?;
        return Ok(r.job);
    }
    let (job, stake, funding, origin) = if request["operation"] == "fifty-admit" {
        let r: AdmissionRequest = serde_json::from_value(request["admission"].clone())?;
        adapter.validate_cell(&r.receipt)?;
        (r.job, r.stake, r.funding, r.job_origin)
    } else {
        anyhow::ensure!(
            request["operation"] == "fifty-receipt",
            "unsupported fifty operation"
        );
        let r: ReceiptRequest = serde_json::from_value(request["receipt"].clone())?;
        (r.job, r.stake, r.funding, r.job_origin)
    };
    owns(key, &stake, &funding)?;
    adapter.validate_cell(&stake)?;
    adapter.validate_job_origin(&job, &origin)?;
    let view = adapter.validate_job(&job)?;
    anyhow::ensure!(
        view.network == crate::governance::network_id("kaspa-mainnet"),
        "fifty job network differs"
    );
    Ok(job)
}

pub(super) fn build(request: &Value, key: &Keypair) -> Result<Value> {
    let owner = hex::encode(key.x_only_public_key().0.serialize());
    let job = validate(request, &owner).map_err(|e| e.to_string())?;
    let adapter = crate::fifty::adapter_for_cell(&job).map_err(|e| e.to_string())?;
    let extra = extra_funding(request, &owner).map_err(|e| e.to_string())?;
    let mut fee_override = None;
    for _ in 0..8 {
        let mut prepared = if request["operation"] == "fifty-activate" {
            let mut r: ActivationRequest = serde_json::from_value(request["activation"].clone())?;
            if let Some(fee) = fee_override {
                r.funding.fee = fee;
            }
            adapter.prepare_activation_funded(&r, &extra)
        } else if request["operation"] == "fifty-admit" {
            let mut r: AdmissionRequest = serde_json::from_value(request["admission"].clone())?;
            if let Some(fee) = fee_override {
                r.funding.fee = fee;
            }
            adapter.prepare_admission_funded(&r, &extra)
        } else {
            let mut r: ReceiptRequest = serde_json::from_value(request["receipt"].clone())?;
            if let Some(fee) = fee_override {
                r.funding.fee = fee;
            }
            adapter.prepare_receipt_funded(&r, &extra)
        }
        .map_err(|e| e.to_string())?;
        prepared.prepare_for_signing().map_err(|e| e.to_string())?;
        let unsigned_transaction = rpc(&prepared.transaction);
        let signature_slots = prepared.signature_slots.clone();
        let populated = PopulatedTransaction::new(&prepared.transaction, prepared.entries.clone());
        let mut signatures = BTreeMap::new();
        for &index in &prepared.signature_slots {
            let digest = calc_schnorr_signature_hash(
                &populated,
                index,
                SIG_HASH_ALL,
                &SigHashReusedValuesUnsync::new(),
            );
            let signature = SECP256K1
                .sign_schnorr_no_aux_rand(&Message::from_digest_slice(&digest.as_bytes())?, key);
            let mut bytes = signature.as_ref().to_vec();
            bytes.push(1);
            signatures.insert(index, bytes);
        }
        let tx = prepared
            .complete_signatures(&signatures)
            .map_err(|e| e.to_string())?;
        let mut executed = tx.clone();
        argent_runtime::execute_transaction_with_covenants(
            &mut executed,
            prepared.entries.clone(),
        )?;
        if tx
            .inputs
            .iter()
            .zip(&executed.inputs)
            .any(|(signed, actual)| {
                signed.compute_commit.compute_budget().unwrap_or_default()
                    < actual.compute_commit.compute_budget().unwrap_or_default()
            })
        {
            return Err(format!(
                "fifty committed compute budget exceeded: frozen {:?}, measured {:?}",
                tx.inputs
                    .iter()
                    .map(|i| i.compute_commit.compute_budget().unwrap_or_default())
                    .collect::<Vec<_>>(),
                executed
                    .inputs
                    .iter()
                    .map(|i| i.compute_commit.compute_budget().unwrap_or_default())
                    .collect::<Vec<_>>()
            )
            .into());
        }
        let mut measured_tx = tx.clone();
        let measured = mass(&mut measured_tx, &prepared.entries)?;
        if measured_tx.storage_mass() != tx.storage_mass() {
            return Err("fifty signed storage mass changed".into());
        }
        let inputs = prepared
            .entries
            .iter()
            .try_fold(0u64, |sum, e| sum.checked_add(e.amount))
            .ok_or("input overflow")?;
        let outputs = tx
            .outputs
            .iter()
            .try_fold(0u64, |sum, o| sum.checked_add(o.value))
            .ok_or("output overflow")?;
        let fee = inputs.checked_sub(outputs).ok_or("output value creation")?;
        let ceiling = uint(&request["max_fee_sompi"])?;
        if fee == 0 {
            return Err("positive fifty fee required".into());
        }
        if fee > ceiling {
            return Err(crate::wallet::FeeCeilingExceeded {
                required: fee,
                ceiling,
            }
            .into());
        }
        let mut rates = request.clone();
        if rates["fee_rate_milli"].is_null() {
            rates["fee_rate_milli"] = json!("1000");
        }
        let needed = FeePolicy::from_request(&rates)?.required(measured, &tx)?;
        if needed > ceiling {
            return Err(crate::wallet::FeeCeilingExceeded {
                required: needed,
                ceiling,
            }
            .into());
        }
        if fee < needed {
            fee_override = Some(needed);
            continue;
        }
        // Execute again against finalized compute/storage metadata before releasing.
        let mut result = json!({
        "profile":if adapter.uses_server_clock(){
            crate::fifty_manifest::PROFILE_V3
        }else{
            crate::fifty_manifest::PROFILE_V2
        },
        "txid":tx.id().to_string(),
        "unsigned_transaction":unsigned_transaction,
        "signature_slots":signature_slots,
        "transaction":rpc(&tx),
        "inputs":tx.inputs.iter().map(|i|json!({
        "txid":i.previous_outpoint.transaction_id.to_string(),
        "index":i.previous_outpoint.index
        })).collect::<Vec<_>>(),
        "input_utxos":tx.inputs.iter().zip(&prepared.entries).map(|(i,
        e)|proof(&i.previous_outpoint,
        e)).collect::<Vec<_>>(),
        "fee_sompi":fee.to_string(),
        "mass":measured,
        "next_states":prepared.next_states,
        "vm_checked":true
        });
        result["fifty_extra_funding"] = serde_json::to_value(&extra)?;
        if request["operation"] == "fifty-activate" {
            let r: ActivationRequest = serde_json::from_value(request["activation"].clone())?;
            result["fifty_activation_request"] = serde_json::to_value(r)?;
            result["fee_rate_milli"] = rates["fee_rate_milli"].clone();
            if !rates["minimum_relay_fee_rate_milli"].is_null() {
                result["minimum_relay_fee_rate_milli"] =
                    rates["minimum_relay_fee_rate_milli"].clone();
            }
        }
        if request["operation"] == "fifty-receipt" || request["operation"] == "fifty-admit" {
            let r: ReceiptRequest = if request["operation"] == "fifty-admit" {
                let a: AdmissionRequest = serde_json::from_value(request["admission"].clone())?;
                ReceiptRequest {
                    job: a.job,
                    job_origin: a.job_origin,
                    stake: a.stake,
                    token: a.token,
                    stake_origin: a.stake_origin,
                    value: a.value,
                    funding: a.funding,
                }
            } else {
                serde_json::from_value(request["receipt"].clone())?
            };
            if request["operation"] == "fifty-receipt" {
                result["fifty_receipt_request"] = serde_json::to_value(&r)?;
            }
            result["fee_rate_milli"] = rates["fee_rate_milli"].clone();
            if !rates["minimum_relay_fee_rate_milli"].is_null() {
                result["minimum_relay_fee_rate_milli"] =
                    rates["minimum_relay_fee_rate_milli"].clone();
            }
            let stored = match r.stake.state.get("birthDaa") {
                Some(argent_runtime::ArtifactValue::Bytes(bytes)) if bytes.len() == 8 => {
                    u64::from_le_bytes(bytes.as_slice().try_into()?)
                }
                _ => return Err("fifty stake birth metadata missing".into()),
            };
            if !r.stake.state.contains_key("totalAtoms") {
                return Err("only V5 stake state is supported".into());
            }
            {
                let st = &r.stake.state;
                let amount = |name: &str| -> Result<u64> {
                    match st.get(name) {
                        Some(argent_runtime::ArtifactValue::Bytes(v)) if v.len() == 8 => {
                            Ok(u64::from_le_bytes(v.as_slice().try_into()?))
                        }
                        _ => Err("v5 amount missing".into()),
                    }
                };
                let genesis = match st.get("genesisAtoms") {
                    Some(argent_runtime::ArtifactValue::Int(n)) if *n > 0 => *n as u64,
                    _ => return Err("v5 genesis missing".into()),
                };
                let state = crate::stake_v5::StakeState {
                    network: crate::governance::network_id("kaspa-mainnet"),
                    node: key.x_only_public_key().0.serialize(),
                    amount_atoms: amount("totalAtoms")?,
                    genesis_atoms: genesis,
                    origin_author: crate::covenant_common::Outpoint::from_native(r.stake_origin),
                    birth_daa: if stored == 0 {
                        r.stake.utxo.block_daa_score
                    } else {
                        stored
                    },
                };
                crate::stake_v5::builder::descriptor(&mut result, &state)
                    .map_err(|e| e.to_string())?;
            }
            result["fifty_origin"] = json!({
            "job_origin":r.job_origin,
            "stake_origin":r.stake_origin,
            "stake_id":r.stake.id().map_err(|e|e.to_string())?.to_string(),
            "gate_birth_daa":stored,
            "origin_daa":if stored==0{
            r.stake.utxo.block_daa_score
            }else{
            stored
            }
            });
        }
        crate::wallet::operator::attach_input_proofs(&mut result, &json!({}))
            .map_err(|e| e.to_string())?;
        verify_prepared(&result)?;
        return Ok(result);
    }
    Err("fifty fee convergence failed".into())
}

/// Keyless public preview for a typed Fifty action. The signer later repeats
/// construction, verifies the full signed VM path, and compares exact bytes.
pub(crate) fn preview(request: &Value, node_key: &str) -> Result<Value> {
    let job = validate(request, node_key).map_err(|e| e.to_string())?;
    let adapter = crate::fifty::adapter_for_cell(&job).map_err(|e| e.to_string())?;
    let extra = extra_funding(request, node_key).map_err(|e| e.to_string())?;
    let mut fee_override = None;
    for _ in 0..8 {
        let mut prepared = if request["operation"] == "fifty-activate" {
            let mut r: ActivationRequest = serde_json::from_value(request["activation"].clone())?;
            if let Some(fee) = fee_override {
                r.funding.fee = fee;
            }
            adapter.prepare_activation_funded(&r, &extra)
        } else if request["operation"] == "fifty-admit" {
            let mut r: AdmissionRequest = serde_json::from_value(request["admission"].clone())?;
            if let Some(fee) = fee_override {
                r.funding.fee = fee;
            }
            adapter.prepare_admission_funded(&r, &extra)
        } else {
            let mut r: ReceiptRequest = serde_json::from_value(request["receipt"].clone())?;
            if let Some(fee) = fee_override {
                r.funding.fee = fee;
            }
            adapter.prepare_receipt_funded(&r, &extra)
        }
        .map_err(|e| e.to_string())?;
        prepared.prepare_for_signing().map_err(|e| e.to_string())?;
        let mut measured_tx = prepared.transaction.clone();
        let measured = mass(&mut measured_tx, &prepared.entries)?;
        if measured_tx.storage_mass() != prepared.transaction.storage_mass() {
            return Err("fifty unsigned storage mass changed".into());
        }
        let inputs = prepared
            .entries
            .iter()
            .try_fold(0u64, |sum, e| sum.checked_add(e.amount))
            .ok_or("input overflow")?;
        let outputs = prepared
            .transaction
            .outputs
            .iter()
            .try_fold(0u64, |sum, o| sum.checked_add(o.value))
            .ok_or("output overflow")?;
        let fee = inputs.checked_sub(outputs).ok_or("output value creation")?;
        let ceiling = uint(&request["max_fee_sompi"])?;
        if fee == 0 || fee > ceiling {
            return Err("fifty fee exceeds ceiling".into());
        }
        let mut rates = request.clone();
        if rates["fee_rate_milli"].is_null() {
            rates["fee_rate_milli"] = json!("1000");
        }
        let needed = FeePolicy::from_request(&rates)?.required(measured, &prepared.transaction)?;
        if needed > ceiling {
            return Err("fifty relay fee exceeds ceiling".into());
        }
        if fee < needed {
            fee_override = Some(needed);
            continue;
        }
        let inputs = prepared
            .transaction
            .inputs
            .iter()
            .zip(&prepared.entries)
            .map(|(input, entry)| proof(&input.previous_outpoint, entry))
            .collect::<Vec<_>>();
        return Ok(json!({
            "profile":if adapter.uses_server_clock(){crate::fifty_manifest::PROFILE_V3}else{crate::fifty_manifest::PROFILE_V2},
            "transaction":rpc(&prepared.transaction),
            "input_utxos":inputs,
            "fee_sompi":fee.to_string(),
            "mass":measured,
            "signature_slots":prepared.signature_slots,
            "txid":prepared.transaction.id().to_string()
        }));
    }
    Err("fifty fee convergence failed".into())
}
