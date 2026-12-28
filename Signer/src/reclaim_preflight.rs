//! Additional checks for a future automatic reclaim. No IPC permission,
//! signing or submission is granted here. Manual admin reclaim stays separate.
use crate::transaction::preflight_oracle_value_flow;
use anyhow::{Result, ensure};
use serde_json::Value;

pub const MAX_FEE: u64 = 15_000_000;

pub fn check_request(v: &Value, limit: u64) -> Result<()> {
    ensure!((1..=MAX_FEE).contains(&limit), "receipt fee limit exceeded");
    let r = &v["receipt"]["utxo"]["outpoint"];
    let f = &v["funding_utxos"][0]["outpoint"];
    ensure!(
        v["funding_utxos"].as_array().is_some_and(|a| a.len() == 1)
            && r["index"] == 3
            && f["index"] == 4
            && r["transactionId"].is_string()
            && r["transactionId"] == f["transactionId"],
        "expected paired admission and own reward"
    );
    Ok(())
}

/// The caller must independently verify terminal job evidence, ownership,
/// receipt state, live inputs and the pinned VM before authorizing a spend.
pub fn check_return(
    prepared: &Value,
    node: &str,
    admission_txid: &str,
    stake_id: &str,
    configured_limit: u64,
) -> Result<()> {
    ensure!(
        (1..=MAX_FEE).contains(&configured_limit),
        "reclaim disabled or limit too high"
    );
    preflight_oracle_value_flow(prepared, node, configured_limit)?;
    let proofs = &prepared["input_utxos"];
    let outputs = &prepared["transaction"]["outputs"];
    ensure!(
        proofs.as_array().is_some_and(|p| p.len() == 2)
            && outputs.as_array().is_some_and(|o| o.len() == 2),
        "unexpected reclaim shape"
    );
    let script = format!("20{node}ac");
    ensure!(
        proofs[0]["outpoint"]["transactionId"] == admission_txid
            && proofs[0]["outpoint"]["index"] == 3
            && proofs[0]["utxoEntry"]["covenantId"] == stake_id
            && proofs[0]["utxoEntry"]["amount"] == "50000000"
            && proofs[1]["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"] == script
            && proofs[1]["utxoEntry"]["covenantId"].is_null(),
        "wrong receipt or funding source"
    );
    ensure!(
        outputs[0]["amount"] == "50000000"
            && outputs
                .as_array()
                .unwrap()
                .iter()
                .all(|o| o["scriptPublicKey"]["scriptPublicKey"] == script
                    && o["covenant"].is_null()),
        "receipt and change must return to the same wallet"
    );
    Ok(())
}
