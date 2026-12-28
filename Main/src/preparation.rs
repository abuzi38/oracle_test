//! Read-only preparation of a financial action; the coordinator owns all writes.
use crate::{
    chain::ChainVerifier,
    config::Config,
    indexer::JobRecord,
    stake::{discover_receipt, discover_stake, prepared_inputs, select_funding},
    store::FrozenObservation,
    worker::{Action, Eligibility, choose_action, validate_admission_reward},
};
use anyhow::{Context, Result, ensure};
use argent_runtime::ArtifactValue;
use oracle_node::{
    chain::rpc::Rpc,
    fifty::{self, ActivationRequest, AdmissionRequest, ChainCell, ReceiptRequest},
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc};

pub struct PreparedWork {
    pub action: Action,
    pub job_id: String,
    pub head_outpoint: String,
    pub txid: String,
    pub admission_previous_pool_sompi: Option<u64>,
    pub intent: Value,
    pub preview: Value,
    pub inputs: Vec<ChainCell>,
}

impl PreparedWork {
    pub fn action_name(&self) -> &'static str {
        match self.action {
            Action::Activate => "activate",
            Action::Receipt => "receipt",
            Action::Admit => "admit",
        }
    }
    pub fn signer_request(&self) -> Value {
        json!({"operation":"submit_oracle", "action":self.action_name(), "profile":self.preview["profile"], "intent":self.intent,
            "prepared":{"transaction":self.preview["transaction"], "input_utxos":self.preview["input_utxos"], "fee_sompi":self.preview["fee_sompi"], "mass":self.preview["mass"], "signature_slots":self.preview["signature_slots"], "txid":self.preview["txid"]}})
    }
}

/// A low offer may only finish an existing, matching receipt. The worker
/// additionally checks the durable receipt proof before dispatch and submission.
pub(crate) struct Offer {
    pub reward: u64,
    pub manifest_hash: String,
    pub admission_only: bool,
}

impl Offer {
    pub fn allows(&self, action: Action) -> bool {
        !self.admission_only || action == Action::Admit
    }
}

/// The adapter must be selected by the pinned cell, never by the manifest.
pub(crate) fn bound_offer(
    adapter: &fifty::FiftyAdapter,
    cell: &ChainCell,
    manifest: &Value,
    floor: u64,
) -> Result<Offer> {
    let reward = adapter.reward(cell)?;
    ensure!(
        cell.actor == fifty::JOB
            && adapter.profile() == manifest["profile"]
            && reward == oracle_node::fifty_manifest::reward_sompi(manifest)?,
        "job terms differ"
    );
    let manifest_hash = oracle_node::fifty_manifest::hash(manifest)?;
    ensure!(
        matches!(cell.state.get("manifestHash"), Some(ArtifactValue::Bytes(hash))
            if hex::encode(hash) == manifest_hash),
        "job does not commit to this manifest"
    );
    Ok(Offer {
        reward,
        manifest_hash,
        admission_only: reward < floor,
    })
}

pub fn prepare(
    config: &Config,
    rpc: Arc<dyn Rpc>,
    record: JobRecord,
    frozen: FrozenObservation,
    daa: u64,
    median: u64,
    reserved_outpoints: BTreeSet<String>,
) -> Result<Option<PreparedWork>> {
    ensure!(
        frozen.job_id == record.id && frozen.node_key == config.node_key,
        "frozen answer identity differs"
    );
    ensure!(
        frozen.manifest_hash == oracle_node::fifty_manifest::hash(&record.manifest)?,
        "frozen answer manifest differs"
    );
    let query_at = record.manifest["query_at"]
        .as_u64()
        .context("job query time missing")?;
    let live = ChainVerifier::new(Arc::clone(&rpc)).refresh_job(&record)?;
    let adapter = fifty::adapter_for_cell(&live.job)?;
    let view = adapter.validate_job(&live.job)?;
    let offer = bound_offer(
        &adapter,
        &live.job,
        &record.manifest,
        config.min_reward_sompi,
    )?;
    if offer.admission_only && record.phase != 1 {
        return Ok(None);
    }
    let job_birth_daa = if record.phase == 0 {
        live.job.utxo.block_daa_score
    } else {
        view.birth_daa
    };
    ensure!(job_birth_daa > 0, "job birth DAA missing");
    if !adapter.uses_server_clock()
        && median
            <= query_at
                .checked_mul(1000)
                .context("job query time overflow")?
    {
        return Ok(None);
    }
    let stake = discover_stake(
        rpc.as_ref(),
        &config.stake_descriptor,
        &config.node_key,
        job_birth_daa,
        daa,
    )?;
    let value = fifty::parse_decimal(&frozen.selected_value)?;
    let receipt = if record.phase == 1 {
        discover_receipt(rpc.as_ref(), &live.job, &stake, &config.node_key, &value)?
    } else {
        None
    };
    let already_answered = view
        .records
        .iter()
        .any(|entry| entry.len() >= 32 && hex::encode(&entry[..32]) == config.node_key);
    let Some(action) = choose_action(&Eligibility {
        phase: record.phase,
        answer_count: view.count,
        already_answered,
        stake_atoms: stake.amount_atoms as i64,
        stake_birth_daa: stake.birth_daa,
        job_birth_daa,
        current_daa: daa,
        has_matching_receipt: receipt.is_some(),
    })?
    else {
        return Ok(None);
    };
    // A missing or orphaned receipt must never turn a continuation into
    // a second paid receipt when the operator has raised the floor.
    if !offer.allows(action) {
        return Ok(None);
    }
    if action == Action::Activate
        && live.job.state.get("authorityKind") != Some(&ArtifactValue::Int(0))
    {
        return Ok(None);
    }
    let carrier = if action == Action::Receipt {
        fifty::KAS / 2
    } else {
        0
    };
    let fee_rate = recommended_fee_milli(&rpc.call("getFeeEstimate", &json!({}))?)?;
    let funding = select_funding(
        rpc.as_ref(),
        &config.node_key,
        carrier,
        1_000_000u64.min(config.max_fee_sompi),
        config.max_fee_sompi,
        64,
        &reserved_outpoints,
    )?;
    let mut intent = json!({"node_key":config.node_key,"max_fee_sompi":config.max_fee_sompi.to_string(),"fee_rate_milli":fee_rate.to_string(),"fifty_extra_funding":funding.extra});
    let operation = match action {
        Action::Activate => {
            intent["activation"] = serde_json::to_value(ActivationRequest {
                job: live.job.clone(),
                pledge: live.pledge.context("activation pledge missing")?,
                token: live.token.context("activation token missing")?,
                job_origin: record.origin,
                consumer: None,
                manifest: oracle_node::protocol::canonical(&record.manifest)?,
                funding: funding.primary,
            })?;
            "fifty-activate"
        }
        Action::Receipt => {
            intent["receipt"] = serde_json::to_value(ReceiptRequest {
                job: live.job.clone(),
                job_origin: record.origin,
                stake: stake.gate,
                token: stake.token,
                stake_origin: stake.stake_origin,
                value,
                funding: funding.primary,
            })?;
            "fifty-receipt"
        }
        Action::Admit => {
            intent["admission"] = serde_json::to_value(AdmissionRequest {
                job: live.job.clone(),
                job_origin: record.origin,
                stake: stake.gate,
                token: stake.token,
                stake_origin: stake.stake_origin,
                receipt: receipt.context("admission receipt missing")?,
                value,
                funding: funding.primary,
                current_daa: daa,
            })?;
            "fifty-admit"
        }
    };
    intent["operation"] = json!(operation);
    let preview = oracle_node::signer_bridge::preview_oracle(&intent, &config.node_key)?;
    ensure!(
        preview["profile"] == record.manifest["profile"],
        "prepared Oracle profile differs from job"
    );
    let txid = preview["txid"]
        .as_str()
        .context("preview transaction ID missing")?
        .to_owned();
    let pool = if action == Action::Admit {
        let output = &preview["transaction"]["outputs"][2]["amount"];
        let successor = output
            .as_str()
            .and_then(|v| v.parse().ok())
            .or_else(|| output.as_u64())
            .context("unsigned integer missing")?;
        validate_admission_reward(
            &preview["transaction"],
            &config.node_key,
            live.job.utxo.amount,
            successor,
            offer.reward,
        )?;
        Some(live.job.utxo.amount)
    } else {
        None
    };
    let inputs = prepared_inputs(&preview)?;
    Ok(Some(PreparedWork {
        action,
        job_id: record.id,
        head_outpoint: format!(
            "{}:{}",
            live.job.outpoint.transaction_id, live.job.outpoint.index
        ),
        txid,
        admission_previous_pool_sompi: pool,
        intent,
        preview,
        inputs,
    }))
}

pub(crate) fn recommended_fee_milli(estimate: &Value) -> Result<u64> {
    use num_traits::ToPrimitive;
    let raw = &estimate["estimate"]["priorityBucket"]["feerate"];
    ensure!(raw.is_string() || raw.is_number(), "fee estimate missing");
    let rate = oracle_node::protocol::decimal(raw.as_str().unwrap_or(&raw.to_string()))?;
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fee_estimate_rounds_up_and_rejects_nonpositive() {
        assert_eq!(
            recommended_fee_milli(&json!({"estimate":{"priorityBucket":{"feerate":"0.0011"}}}))
                .unwrap(),
            2
        );
        assert!(
            recommended_fee_milli(&json!({"estimate":{"priorityBucket":{"feerate":"0"}}})).is_err()
        );
    }
}
