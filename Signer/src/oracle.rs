//! Narrow prepared Fifty2/Fifty3 submission. No signer-side journal or retry.
use crate::{chain::Chain, config::Config, transaction, wallet::Wallet};
use anyhow::{Context, Result, ensure};
use oracle_node::chain::rpc::Rpc;
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// A checked request failed before the Signer called submitTransaction.
/// The transaction ID lets Main bind this outcome to its durable intent.
#[derive(Debug)]
pub struct PreSubmitFailure {
    pub txid: String,
    pub message: String,
}

impl std::fmt::Display for PreSubmitFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PreSubmitFailure {}

pub fn submit(
    request: &Value,
    wallet: &Wallet,
    rpc: Arc<dyn Rpc>,
    config: &Config,
) -> Result<Value> {
    let expected_txid = request["prepared"]["txid"]
        .as_str()
        .filter(|value| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(str::to_owned);
    let built = prepare(request, wallet, Arc::clone(&rpc), config).map_err(|error| {
        if let Some(txid) = expected_txid {
            let mut message = error.to_string();
            while message.len() > 1024 {
                message.pop();
            }
            anyhow::Error::new(PreSubmitFailure { txid, message })
        } else {
            error
        }
    })?;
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

fn prepare(request: &Value, wallet: &Wallet, rpc: Arc<dyn Rpc>, config: &Config) -> Result<Value> {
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
        matches!(
            profile,
            "oracle-fifty-atomic/2" | "oracle-fifty-atomic/3" | "oracle-fifty-atomic/4"
        ),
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
    retry_live_inputs(
        5,
        Duration::from_secs(2),
        Duration::from_millis(400),
        || oracle_node::signer_bridge::validate_live(Arc::clone(&rpc), &built),
    )?;
    Ok(built)
}

/// A bounded pre-submit UTXO visibility window. It never retries submission.
fn retry_live_inputs(
    attempts: usize,
    budget: Duration,
    interval: Duration,
    mut validate: impl FnMut() -> Result<()>,
) -> Result<()> {
    let deadline = Instant::now() + budget;
    for index in 0..attempts {
        match validate() {
            Ok(()) => return Ok(()),
            Err(error) => {
                let retryable = error
                    .chain()
                    .any(|cause| cause.to_string() == "prepared input no longer live");
                if !retryable || index + 1 == attempts || Instant::now() >= deadline {
                    return Err(error);
                }
                std::thread::sleep(
                    interval.min(deadline.saturating_duration_since(Instant::now())),
                );
            }
        }
    }
    anyhow::bail!("live input validation attempts missing")
}

#[cfg(test)]
mod pre_submit_tests {
    use super::*;

    #[test]
    fn transient_input_visibility_recovers_within_one_signer_request() {
        let mut calls = 0;
        retry_live_inputs(3, Duration::from_secs(1), Duration::ZERO, || {
            calls += 1;
            if calls == 1 {
                anyhow::bail!("prepared input no longer live")
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(calls, 2);
    }

    #[test]
    fn input_visibility_wait_is_finite() {
        let mut calls = 0;
        let error = retry_live_inputs(3, Duration::from_secs(1), Duration::ZERO, || {
            calls += 1;
            anyhow::bail!("prepared input no longer live")
        })
        .unwrap_err();
        assert_eq!(calls, 3);
        assert_eq!(error.to_string(), "prepared input no longer live");
    }

    #[test]
    fn permanent_error_and_expired_budget_do_not_retry() {
        let mut calls = 0;
        retry_live_inputs(5, Duration::from_secs(1), Duration::ZERO, || {
            calls += 1;
            anyhow::bail!("prepared input changed")
        })
        .unwrap_err();
        assert_eq!(calls, 1);

        calls = 0;
        retry_live_inputs(5, Duration::ZERO, Duration::ZERO, || {
            calls += 1;
            anyhow::bail!("prepared input no longer live")
        })
        .unwrap_err();
        assert_eq!(calls, 1);
    }
}
