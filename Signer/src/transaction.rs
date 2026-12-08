//! Prepared transaction checks before any wallet signature is released.
use anyhow::{Result, ensure};
use serde_json::Value;
use std::collections::BTreeSet;

/// Verify that exact proven input value covers every output and the claimed fee.
pub fn validate_fee(inputs: u64, outputs: u64, claimed_fee: u64, max_fee: u64) -> Result<u64> {
    let fee = inputs
        .checked_sub(outputs)
        .ok_or_else(|| anyhow::anyhow!("transaction overspends"))?;
    ensure!(
        fee > 0 && fee == claimed_fee && fee <= max_fee,
        "transaction fee is invalid"
    );
    Ok(fee)
}

fn canonical_u64(value: &Value) -> Result<u64> {
    let raw = value
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("canonical unsigned decimal string required"))?;
    ensure!(
        !raw.is_empty()
            && (raw == "0" || !raw.starts_with('0'))
            && raw.bytes().all(|byte| byte.is_ascii_digit()),
        "noncanonical unsigned decimal string"
    );
    Ok(raw.parse()?)
}

fn point(value: &Value) -> Result<(String, u32)> {
    let id = value["transactionId"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("transaction ID missing"))?;
    ensure!(
        id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "invalid transaction ID"
    );
    let index = value["index"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("output index missing"))?;
    ensure!(index <= u32::MAX as u64, "output index exceeds bound");
    Ok((id.to_ascii_lowercase(), index as u32))
}

fn script(value: &Value) -> Result<Vec<u8>> {
    ensure!(
        value["version"].as_u64() == Some(0),
        "unsupported script version"
    );
    let bytes = value["scriptPublicKey"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("script missing"))?;
    Ok(hex::decode(bytes)?)
}

/// A necessary worker-side KAS conservation check, before pinned-contract and VM checks.
/// This function alone never authorizes signing or broadcast.
pub fn preflight_oracle_value_flow(
    prepared: &Value,
    wallet_public_key_hex: &str,
    max_fee: u64,
) -> Result<()> {
    preflight_oracle_value_flow_with_commitment(prepared, wallet_public_key_hex, max_fee, 0)
}

/// A receipt deliberately moves exactly 0.5 KAS from wallet funding into its
/// pinned refundable covenant carrier. The caller must enforce the receipt
/// profile independently before allowing this commitment.
pub fn preflight_oracle_value_flow_with_commitment(
    prepared: &Value,
    wallet_public_key_hex: &str,
    max_fee: u64,
    max_commitment: u64,
) -> Result<()> {
    let wallet_key = hex::decode(wallet_public_key_hex)?;
    ensure!(wallet_key.len() == 32, "wallet key width differs");
    let mut wallet_script = Vec::with_capacity(34);
    wallet_script.push(32);
    wallet_script.extend_from_slice(&wallet_key);
    wallet_script.push(0xac);
    let inputs = prepared["transaction"]["inputs"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("transaction inputs missing"))?;
    let proofs = prepared["input_utxos"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("input proofs missing"))?;
    ensure!(
        !inputs.is_empty() && inputs.len() <= 64 && inputs.len() == proofs.len(),
        "input proof count differs"
    );
    let mut seen = BTreeSet::new();
    let mut total_inputs = 0u64;
    let mut wallet_inputs = 0u64;
    let mut covenant_inputs = 0usize;
    for (input, proof) in inputs.iter().zip(proofs) {
        let actual = point(&input["previousOutpoint"])?;
        let claimed = point(&proof["outpoint"])?;
        ensure!(
            actual == claimed && seen.insert(actual),
            "input proof identity differs or duplicates"
        );
        let entry = &proof["utxoEntry"];
        ensure!(
            entry["isCoinbase"] == false,
            "non-coinbase input proof required"
        );
        let amount = canonical_u64(&entry["amount"])?;
        total_inputs = total_inputs
            .checked_add(amount)
            .ok_or_else(|| anyhow::anyhow!("input amount overflow"))?;
        let spk = script(&entry["scriptPublicKey"])?;
        if spk == wallet_script {
            ensure!(
                entry["covenantId"].is_null(),
                "wallet funding has covenant binding"
            );
            wallet_inputs = wallet_inputs
                .checked_add(amount)
                .ok_or_else(|| anyhow::anyhow!("wallet amount overflow"))?;
        } else {
            let id = entry["covenantId"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("foreign ordinary input is forbidden"))?;
            ensure!(
                id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "invalid covenant binding"
            );
            covenant_inputs += 1;
        }
    }
    ensure!(
        wallet_inputs > 0 && covenant_inputs > 0,
        "Oracle transaction requires wallet funding and a covenant input"
    );
    let outputs = prepared["transaction"]["outputs"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("transaction outputs missing"))?;
    ensure!(
        !outputs.is_empty() && outputs.len() <= 64,
        "output count exceeds bound"
    );
    let mut total_outputs = 0u64;
    let mut wallet_outputs = 0u64;
    for output in outputs {
        let amount = canonical_u64(&output["amount"])?;
        total_outputs = total_outputs
            .checked_add(amount)
            .ok_or_else(|| anyhow::anyhow!("output amount overflow"))?;
        let spk = script(&output["scriptPublicKey"])?;
        if spk == wallet_script {
            wallet_outputs = wallet_outputs
                .checked_add(amount)
                .ok_or_else(|| anyhow::anyhow!("wallet output overflow"))?;
        } else {
            ensure!(
                !(spk.len() == 34 && spk[0] == 32 && spk[33] == 0xac),
                "Oracle transaction sends KAS to a foreign wallet"
            );
        }
    }
    let fee = validate_fee(
        total_inputs,
        total_outputs,
        canonical_u64(&prepared["fee_sompi"])?,
        max_fee,
    )?;
    ensure!(
        wallet_inputs.saturating_sub(wallet_outputs) <= fee.saturating_add(max_commitment),
        "Oracle transaction diverts wallet principal"
    );
    Ok(())
}
