//! Narrow prepared Fifty2/Fifty3 submission. No signer-side journal or retry.
use crate::{chain::Chain, config::Config, transaction, wallet::Wallet};
use anyhow::{Context, Result, ensure};
use oracle_node::chain::rpc::Rpc;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

pub fn submit(
    request: &Value,
    wallet: &Wallet,
    rpc: Arc<dyn Rpc>,
    config: &Config,
) -> Result<Value> {
    let action = request["action"]
        .as_str()
        .context("Oracle action missing")?;
    let operation = match action {
        "activate" => "fifty-activate",
        "receipt" => "fifty-receipt",
        "admit" => "fifty-admit",
        _ => anyhow::bail!("unsupported Oracle action"),
    };
    let profile = request["profile"]
        .as_str()
        .context("Oracle profile missing")?;
    ensure!(
        matches!(profile, "oracle-fifty-atomic/2" | "oracle-fifty-atomic/3"),
        "unsupported Oracle profile"
    );
    let intent = request["intent"]
        .as_object()
        .context("typed Fifty request missing")?;
    ensure!(
        intent.get("operation") == Some(&json!(operation)),
        "Oracle action differs from typed request"
    );
    ensure!(
        intent.get("node_key") == Some(&json!(wallet.public_key_hex())),
        "Oracle wallet identity differs"
    );
    let max_fee = intent
        .get("max_fee_sompi")
        .and_then(Value::as_str)
        .context("Oracle fee ceiling missing")?
        .parse::<u64>()?;
    ensure!(
        max_fee > 0 && max_fee <= config.max_fee_sompi,
        "Oracle fee ceiling exceeds signer limit"
    );
    let unsigned = request["prepared"]
        .as_object()
        .context("prepared unsigned transaction missing")?;
    for field in [
        "transaction",
        "input_utxos",
        "fee_sompi",
        "mass",
        "signature_slots",
        "txid",
    ] {
        ensure!(
            unsigned.contains_key(field),
            "prepared Oracle field missing: {field}"
        );
    }
    // The pinned builder reconstructs the exact action and verifies its VM and
    // covenant witness. Its signed result is never substituted for caller data.
    let built =
        oracle_node::signer_bridge::build_oracle(&Value::Object(intent.clone()), wallet.keypair())?;
    ensure!(
        built["profile"] == profile,
        "Oracle profile differs from pinned script"
    );
    for (field, expected) in [
        ("transaction", &built["unsigned_transaction"]),
        ("input_utxos", &built["input_utxos"]),
        ("fee_sompi", &built["fee_sompi"]),
        ("mass", &built["mass"]),
        ("signature_slots", &built["signature_slots"]),
        ("txid", &built["txid"]),
    ] {
        ensure!(
            unsigned.get(field) == Some(expected),
            "prepared Oracle {field} differs from pinned reconstruction"
        );
    }
    if action == "receipt" {
        transaction::preflight_oracle_value_flow_with_commitment(
            &built,
            &wallet.public_key_hex(),
            config.max_fee_sompi,
            50_000_000,
        )?;
    } else {
        transaction::preflight_oracle_value_flow(
            &built,
            &wallet.public_key_hex(),
            config.max_fee_sompi,
        )?;
    }
    oracle_node::signer_bridge::validate_live(Arc::clone(&rpc), &built)?;
    let txid = built["txid"]
        .as_str()
        .context("signed Oracle transaction ID missing")?;
    let proof = Chain::new(rpc).submit_and_observe(
        &built["transaction"],
        txid,
        Duration::from_millis(config.request_timeout_ms),
    )?;
    Ok(
        json!({"txid":proof.txid,"accepting_block":proof.accepting_block,"fee_sompi":built["fee_sompi"]}),
    )
}
