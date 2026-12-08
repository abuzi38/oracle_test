//! Explicit operator sends: durable before RPC, one attempt, no background resend.
use crate::wallet::operator;
use crate::{
    chain::{Chain, rpc::SubmissionRejected},
    config::{text, uint},
    storage::Store,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

pub fn submit_once(chain: &Chain, store: &Store, prepared: &Value, ceiling: u64) -> Result<Value> {
    ensure!(
        !operator::legacy_financial_payload(prepared),
        "{}",
        operator::LEGACY_RECOVERY
    );
    let txid = text(&prepared["txid"])?;
    let known = store
        .wallet_transaction(txid)?
        .context("transaction must be durably prepared locally")?;
    ensure!(
        known["payload"] == *prepared,
        "prepared transaction differs from frozen local state"
    );
    if known["status"] == "confirmed" {
        return Ok(outcome(prepared, "confirmed", None, false, false));
    }
    ensure!(
        known["status"] == "prepared" || known["status"] == "submitted",
        "only prepared or unresolved transactions may be submitted"
    );
    ensure!(
        store
            .wallet_delivery(txid)?
            .is_none_or(|row| row["status"] != "replaced"),
        "transaction has an explicit replacement; use its current intent"
    );
    operator::validate_prepared(prepared)?;
    ensure!(
        uint(&prepared["fee_sompi"])? <= ceiling,
        "prepared fee exceeds configured budget"
    );
    if chain.is_confirmed(prepared)? {
        store.begin_wallet_submission(txid)?;
        store.mark_wallet_transaction(txid, "confirmed")?;
        store.record_wallet_delivery(txid, "confirmed", None)?;
        return Ok(outcome(prepared, "confirmed", None, false, false));
    }
    if chain.is_in_mempool(prepared).unwrap_or(false) {
        store.begin_wallet_submission(txid)?;
        store.record_wallet_delivery(txid, "accepted", None)?;
        return Ok(outcome(prepared, "accepted", None, true, false));
    }
    let jobs = submission_jobs(store, prepared)?;
    ensure_jobs_ready(store, &jobs)?;
    let requirements = crate::wallet::prepared_fee_requirements(prepared, 100_000)?;
    let relay_minimum = uint(&requirements["minimum_relay_fee_sompi"])?;
    if uint(&prepared["fee_sompi"])? < relay_minimum {
        let reason = format!(
            "Prepared fee {} sompi is below the pinned relay minimum of {relay_minimum} sompi; no transaction was sent.",
            uint(&prepared["fee_sompi"])?
        );
        store.begin_wallet_submission(txid)?;
        store.record_wallet_delivery(txid, "rejected", Some(&reason))?;
        let mut result = outcome(prepared, "rejected", Some(&reason), true, false);
        result["rejection_source"] = "local_relay_policy".into();
        return Ok(result);
    }
    operator::validate_inputs(chain, prepared)?;
    // Recheck closure after live proof RPCs, atomically with the durable marker.
    // This also prevents daemon replay after a crash during the RPC call.
    store.begin_wallet_submission_checked(prepared, || ensure_jobs_ready(store, &jobs))?;
    match chain.submit(prepared) {
        Ok(_) => {
            store.record_wallet_delivery(txid, "accepted", None)?;
            Ok(outcome(prepared, "accepted", None, true, true))
        }
        Err(error) => {
            let status = if error
                .downcast_ref::<SubmissionRejected>()
                .is_some_and(|reject| reject.txid == txid)
            {
                "rejected"
            } else {
                "unknown"
            };
            let reason = error.to_string().chars().take(4096).collect::<String>();
            store.record_wallet_delivery(txid, status, Some(&reason))?;
            Ok(outcome(prepared, status, Some(&reason), true, true))
        }
    }
}
/// Resolve worker intents from durable links and pinned public transaction evidence.
/// Creation and terminal owner refunds deliberately have no execution-state gate.
fn submission_jobs(store: &Store, prepared: &Value) -> Result<std::collections::BTreeSet<String>> {
    let mut jobs: std::collections::BTreeSet<_> = store
        .fifty_submission_jobs(text(&prepared["txid"])?)?
        .into_iter()
        .collect();
    let fields = ["fifty_activation_request", "fifty_receipt_request"];
    let has_job_output = prepared["next_states"]
        .as_array()
        .is_some_and(|states| states.iter().any(|state| state[1] == crate::fifty::JOB));
    if !has_job_output && !fields.iter().any(|field| prepared[*field].is_object()) {
        return Ok(jobs);
    }
    for field in fields {
        if prepared[field].is_object() {
            let job: crate::fifty::ChainCell =
                serde_json::from_value(prepared[field]["job"].clone())?;
            let origin = serde_json::from_value(prepared[field]["job_origin"].clone())?;
            let adapter = crate::fifty::adapter_for_cell(&job)?;
            adapter.validate_job_origin(&job, &origin)?;
            jobs.insert(job.id()?.to_string());
        }
    }
    if let Some(states) = prepared["next_states"].as_array() {
        let tx: kaspa_consensus_core::tx::Transaction =
            crate::chain::rpc::to_native_transaction(&prepared["transaction"])?.try_into()?;
        for state in states.iter().filter(|state| state[1] == crate::fifty::JOB) {
            let (index, actor, state): (u32, String, crate::fifty::State) =
                serde_json::from_value(state.clone())?;
            let job = crate::fifty::ChainCell::from_tx(&tx, index, 0, actor, state)?;
            let adapter = crate::fifty::adapter_for_cell(&job)?;
            let view = adapter.validate_job(&job)?;
            // Phase zero is creation; phases three/four are owner closure/refund.
            if view.phase == 1 || view.phase == 2 {
                if prepared["fifty_origin"].is_object() {
                    let origin =
                        serde_json::from_value(prepared["fifty_origin"]["job_origin"].clone())?;
                    adapter.validate_job_origin(&job, &origin)?;
                }
                jobs.insert(job.id()?.to_string());
            }
        }
    }
    Ok(jobs)
}
fn ensure_jobs_ready(store: &Store, jobs: &std::collections::BTreeSet<String>) -> Result<()> {
    for id in jobs {
        ensure!(
            store.fifty_job_execution_state(id)? == "ready",
            "accepted Fifty job is no longer ready; transaction was not sent; financial evidence and reservations retained"
        );
    }
    Ok(())
}

fn outcome(
    prepared: &Value,
    status: &str,
    reason: Option<&str>,
    reserved: bool,
    sent: bool,
) -> Value {
    let mut result = json!({
    "txid":prepared[
    "txid"
    ],
    "fee_sompi":prepared[
    "fee_sompi"
    ],
    "status":status,
    "delivery_status":status,
    "reason":reason,
    "inputs_reserved":reserved,
    "automatic_retry":false,
    "sent":sent,
    "confirmed":status=="confirmed"
    });
    if !prepared["stake_state"].is_null() {
        result["stake"] = prepared["stake_state"].clone();
    }
    result
}

/// Fee-only manual replacement: identical ordered inputs and economic outputs.
/// The existing last P2PK change output alone may shrink to pay the higher fee.
pub fn validate_replacement(old: &Value, new: &Value) -> Result<()> {
    operator::validate_prepared(old)?;
    operator::validate_prepared(new)?;
    ensure!(
        old["txid"] != new["txid"],
        "replacement must have a new transaction identity"
    );
    ensure!(
        old["inputs"] == new["inputs"]
            && old["input_utxos"] == new["input_utxos"]
            && old["input_addresses"] == new["input_addresses"],
        "replacement must retain every exact ordered input and public proof"
    );
    if !old["operation"].is_null() {
        ensure!(
            old["operation"] == new["operation"],
            "replacement operation differs"
        );
    }
    let mut before = old["transaction"].clone();
    let mut after = new["transaction"].clone();
    let outputs = before["outputs"]
        .as_array()
        .context("replacement outputs missing")?;
    ensure!(
        outputs.len() >= 2,
        "replacement requires a separate final change output"
    );
    let last = outputs.len() - 1;
    ensure!(
        after["outputs"]
            .as_array()
            .is_some_and(|rows| rows.len() == outputs.len()),
        "replacement output count differs"
    );
    let change = &outputs[last];
    ensure!(
        change["covenant"].is_null(),
        "replacement change must be an ordinary output"
    );
    let change_script = text(&change["scriptPublicKey"]["scriptPublicKey"])?;
    ensure!(
        change["scriptPublicKey"]["version"] == 0
            && change_script.len() == 68
            && change_script.starts_with("20")
            && change_script.ends_with("ac"),
        "replacement change must be P2PK"
    );
    ensure!(
        old["input_utxos"]
            .as_array()
            .context("replacement proofs missing")?
            .iter()
            .any(
                |row| row["utxoEntry"]["scriptPublicKey"] == change["scriptPublicKey"]
                    && row["utxoEntry"]["covenantId"].is_null()
            ),
        "replacement change owner has no ordinary funding input"
    );
    let old_fee = uint(&old["fee_sompi"])?;
    let new_fee = uint(&new["fee_sompi"])?;
    ensure!(new_fee > old_fee, "replacement fee must increase");
    let old_change = uint(&change["amount"])?;
    let new_change = uint(&after["outputs"][last]["amount"])?;
    ensure!(
        new_change > 0 && old_change.checked_sub(new_change) == Some(new_fee - old_fee),
        "replacement may only reduce change by its fee increase"
    );
    after["outputs"][last]["amount"] = before["outputs"][last]["amount"].clone();
    for transaction in [&mut before, &mut after] {
        for input in transaction["inputs"]
            .as_array_mut()
            .context("replacement inputs missing")?
        {
            input["signatureScript"] = Value::Null;
        }
        transaction["mass"] = Value::Null;
    }
    ensure!(
        before == after,
        "replacement changes transaction intent beyond signatures, mass and final change"
    );
    Ok(())
}
