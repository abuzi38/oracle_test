//! One-shot operator sends use synthetic funds and an in-process RPC boundary.
//! Rejection and transport ambiguity never release signed input reservations.
use anyhow::{Result, bail};
use oracle_node::{
    chain::{
        Chain,
        rpc::{Rpc, SubmissionRejected},
    },
    config::Config,
    daemon::Daemon,
    storage::Store,
    wallet::{
        Wallet,
        operator::{attach_input_proofs, validate_prepared},
        submission::submit_once,
    },
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
#[derive(Clone, Copy)]
enum Outcome {
    Accept,
    Reject,
    Timeout,
    MisleadingText,
    MismatchedRejection,
}
struct Fixture {
    funding: Value,
    outcome: Outcome,
    submitted: Mutex<Vec<Value>>,
}
impl Rpc for Fixture {
    fn call(&self, method: &str, request: &Value) -> Result<Value> {
        match method {
            "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
            "getBlockDagInfo" => Ok(
                json!({"networkName":"kaspa-mainnet","pastMedianTime":oracle_node::config::now()*1000,"virtualDaaScore":"500"}),
            ),
            "getUtxosByAddresses" => Ok(json!({"entries":[self.funding]})),
            "getMempoolEntry" => bail!("synthetic mempool absence does not prove failure"),
            "getFeeEstimate" => Ok(json!({"estimate":{"priorityBucket":{"feerate":100}}})),
            "submitTransaction" => {
                self.submitted
                    .lock()
                    .unwrap()
                    .push(request["transaction"].clone());
                let native: kaspa_consensus_core::tx::Transaction =
                    oracle_node::chain::rpc::to_native_transaction(&request["transaction"])?
                        .try_into()?;
                match self.outcome {
                    Outcome::Accept => Ok(json!({"transactionId":native.id().to_string()})),
                    Outcome::Reject => Err(anyhow::Error::new(SubmissionRejected {
                        txid: native.id().to_string(),
                        reason: "synthetic fee policy rejection".to_owned(),
                    })),
                    Outcome::Timeout => {
                        bail!("RPC operation timed out after send; receipt unknown")
                    }
                    Outcome::MisleadingText => {
                        bail!("untrusted transport message: transaction rejected: insufficient fee")
                    }
                    Outcome::MismatchedRejection => Err(anyhow::Error::new(SubmissionRejected {
                        txid: "99".repeat(32),
                        reason: "synthetic rejection names another transaction".into(),
                    })),
                }
            }
            _ => bail!("unexpected RPC; no live services permitted"),
        }
    }
}
struct Setup {
    _root: tempfile::TempDir,
    prepared: Value,
    store: Store,
    chain: Chain,
    rpc: Arc<Fixture>,
    config: Config,
}
fn setup(outcome: Outcome) -> Result<Setup> {
    setup_with_fee(outcome, "100000", None)
}
fn setup_with_fee(outcome: Outcome, fee_rate: &str, relay_floor: Option<&str>) -> Result<Setup> {
    let root = tempfile::tempdir()?;
    let wallet = Wallet::new(&root.path().join("synthetic-wallet.json"));
    let identity = wallet.init()?;
    let key = identity["node_key"].as_str().unwrap();
    let funding = json!({"outpoint":{"transactionId":"11".repeat(32),"index":0},"utxoEntry":{"amount":"1000000000","blockDaaScore":"100","isCoinbase":false,"covenantId":null,"scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{key}ac")}}});
    let mut request = json!({"node_key":key,"recipient":identity["address"],"amount_raw":"100000000","funding_utxos":[funding.clone()],"fee_rate_milli":fee_rate,"max_fee_sompi":"10000000"});
    if let Some(floor) = relay_floor {
        request["minimum_relay_fee_rate_milli"] = json!(floor);
    }
    let mut prepared = wallet.call("send-kas", request.clone())?;
    attach_input_proofs(&mut prepared, &request)?;
    validate_prepared(&prepared)?;
    let config = Config::from_value(
        &json!({"database":root.path().join("state.sqlite3"),"wallet":wallet.path,"compiler":PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"),"/bin/silverc"))}),
        root.path(),
    )?;
    let store = Store::open(&config.database, None)?;
    store.save_wallet_transaction(&prepared, "prepared")?;
    let rpc = Arc::new(Fixture {
        funding,
        outcome,
        submitted: Mutex::new(vec![]),
    });
    let chain = Chain::new(rpc.clone(), &config.compiler);
    Ok(Setup {
        _root: root,
        prepared,
        store,
        chain,
        rpc,
        config,
    })
}
fn assert_reserved(s: &Setup) -> Result<()> {
    assert!(s.store.reserved_inputs()?.contains(&("11".repeat(32), 0)));
    assert_eq!(
        s.store
            .prepared_transaction(s.prepared["txid"].as_str().unwrap())?,
        Some(s.prepared.clone())
    );
    Ok(())
}
#[test]
fn accepted_receipt_is_one_send_and_not_a_chain_confirmation() -> Result<()> {
    let s = setup(Outcome::Accept)?;
    let result = submit_once(&s.chain, &s.store, &s.prepared, 10_000_000)?;
    assert_eq!(result["status"], "accepted");
    assert_eq!(s.rpc.submitted.lock().unwrap().len(), 1);
    assert_reserved(&s)?;
    assert_eq!(s.store.wallet_transactions(None)?[0]["status"], "submitted");
    Ok(())
}
#[test]
fn explicit_rejection_is_distinct_from_ambiguous_transport_and_keeps_inputs() -> Result<()> {
    let s = setup(Outcome::Reject)?;
    let result = submit_once(&s.chain, &s.store, &s.prepared, 10_000_000)?;
    assert_eq!(result["status"], "rejected");
    assert_eq!(s.rpc.submitted.lock().unwrap().len(), 1);
    assert_reserved(&s)?;
    assert_eq!(
        s.store
            .wallet_delivery(s.prepared["txid"].as_str().unwrap())?
            .unwrap()["status"],
        "rejected"
    );
    Ok(())
}
#[test]
fn timeout_and_rejection_shaped_untrusted_text_remain_unknown() -> Result<()> {
    for outcome in [
        Outcome::Timeout,
        Outcome::MisleadingText,
        Outcome::MismatchedRejection,
    ] {
        let s = setup(outcome)?;
        let result = submit_once(&s.chain, &s.store, &s.prepared, 10_000_000)?;
        assert_eq!(result["status"], "unknown");
        assert_eq!(s.rpc.submitted.lock().unwrap().len(), 1);
        assert_reserved(&s)?;
    }
    Ok(())
}
#[test]
fn one_shot_send_survives_restart_without_automatic_daemon_rebroadcast() -> Result<()> {
    let s = setup(Outcome::Timeout)?;
    submit_once(&s.chain, &s.store, &s.prepared, 10_000_000)?;
    let reopened = Store::open(&s.config.database, None)?;
    assert!(
        reopened
            .wallet_delivery(s.prepared["txid"].as_str().unwrap())?
            .is_some()
    );
    let mut daemon = Daemon::new(
        s.config.clone(),
        Chain::new(s.chain.rpc.clone(), &s.config.compiler),
        false,
    )?;
    daemon.reconcile(oracle_node::config::now())?;
    assert_eq!(
        s.rpc.submitted.lock().unwrap().len(),
        1,
        "an explicit one-shot command must not become a background resend"
    );
    assert_reserved(&s)?;
    daemon.shutdown(std::time::Duration::from_secs(1));
    Ok(())
}
#[test]
fn repeating_the_explicit_command_only_sends_the_same_frozen_bytes_once_more() -> Result<()> {
    let s = setup(Outcome::Timeout)?;
    let first = submit_once(&s.chain, &s.store, &s.prepared, 10_000_000)?;
    let second = submit_once(&s.chain, &s.store, &s.prepared, 10_000_000)?;
    assert_eq!(first["txid"], second["txid"]);
    let sends = s.rpc.submitted.lock().unwrap();
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[0], sends[1]);
    drop(sends);
    assert_reserved(&s)?;
    Ok(())
}
#[test]
fn budget_or_tampered_preparation_cannot_reach_the_submit_rpc() -> Result<()> {
    let s = setup(Outcome::Accept)?;
    assert!(submit_once(&s.chain, &s.store, &s.prepared, 1).is_err());
    let mut altered = s.prepared.clone();
    altered["transaction"]["outputs"][0]["amount"] = json!("1");
    assert!(submit_once(&s.chain, &s.store, &altered, 10_000_000).is_err());
    assert!(s.rpc.submitted.lock().unwrap().is_empty());
    assert_reserved(&s)?;
    Ok(())
}

#[test]
fn legacy_underpriced_transaction_is_rejected_locally_before_any_send() -> Result<()> {
    let s = setup_with_fee(Outcome::Accept, "1000", Some("1000"))?;
    let result = submit_once(&s.chain, &s.store, &s.prepared, 10_000_000)?;
    assert_eq!(result["status"], "rejected");
    assert_eq!(result["sent"], false);
    assert_eq!(result["rejection_source"], "local_relay_policy");
    assert!(s.rpc.submitted.lock().unwrap().is_empty());
    assert_eq!(
        s.store
            .wallet_delivery(s.prepared["txid"].as_str().unwrap())?
            .unwrap()["status"],
        "rejected"
    );
    assert_reserved(&s)?;
    Ok(())
}

fn alternative(
    s: &Setup,
    rate: &str,
    recipient: Option<String>,
    amount: &str,
    funding: Option<Value>,
) -> Result<Value> {
    let wallet = Wallet::new(&s.config.wallet);
    let info = wallet.info()?;
    let request = json!({"node_key":info["node_key"],"recipient":recipient.unwrap_or_else(||info["address"].as_str().unwrap().to_owned()),"amount_raw":amount,"funding_utxos":[funding.unwrap_or_else(||s.rpc.funding.clone())],"fee_rate_milli":rate,"max_fee_sompi":"10000000"});
    let mut prepared = wallet.call("send-kas", request.clone())?;
    attach_input_proofs(&mut prepared, &request)?;
    validate_prepared(&prepared)?;
    Ok(prepared)
}
#[test]
fn fee_only_manual_replacements_are_atomic_archived_and_reserve_one_shared_set() -> Result<()> {
    let s = setup(Outcome::Timeout)?;
    submit_once(&s.chain, &s.store, &s.prepared, 10_000_000)?;
    let second = alternative(&s, "200000", None, "100000000", None)?;
    s.store
        .save_wallet_replacement(s.prepared["txid"].as_str().unwrap(), &second)?;
    let third = alternative(&s, "300000", None, "100000000", None)?;
    s.store
        .save_wallet_replacement(second["txid"].as_str().unwrap(), &third)?;
    assert_eq!(s.store.reserved_inputs()?.len(), 1);
    for prepared in [&s.prepared, &second, &third] {
        assert_eq!(
            s.store
                .prepared_transaction(prepared["txid"].as_str().unwrap())?,
            Some(prepared.clone())
        );
    }
    assert_eq!(
        s.store
            .wallet_delivery(s.prepared["txid"].as_str().unwrap())?
            .unwrap()["replacement_txid"],
        second["txid"]
    );
    assert_eq!(
        s.store
            .wallet_delivery(second["txid"].as_str().unwrap())?
            .unwrap()["replacement_txid"],
        third["txid"]
    );
    assert!(
        s.store
            .save_wallet_replacement(s.prepared["txid"].as_str().unwrap(), &third)
            .is_err()
    );
    let reopened = Store::open(&s.config.database, None)?;
    assert_eq!(reopened.wallet_transactions(None)?.len(), 3);
    assert_eq!(reopened.reserved_inputs()?, s.store.reserved_inputs()?);
    assert_eq!(
        s.rpc.submitted.lock().unwrap().len(),
        1,
        "preparing a replacement never broadcasts it"
    );
    Ok(())
}
#[test]
fn replacement_cannot_change_recipient_amount_or_any_input() -> Result<()> {
    let s = setup(Outcome::Timeout)?;
    let other = oracle_node::chain::contracts::address(&hex::decode(format!(
        "20{}ac",
        "1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f"
    ))?)?;
    let mut changed_input = s.rpc.funding.clone();
    changed_input["outpoint"]["transactionId"] = json!("22".repeat(32));
    for candidate in [
        alternative(&s, "200000", Some(other), "100000000", None)?,
        alternative(&s, "200000", None, "200000000", None)?,
        alternative(&s, "200000", None, "100000000", Some(changed_input))?,
    ] {
        assert!(
            s.store
                .save_wallet_replacement(s.prepared["txid"].as_str().unwrap(), &candidate)
                .is_err()
        );
        assert_eq!(s.store.wallet_transactions(None)?.len(), 1);
        assert!(
            s.store
                .wallet_delivery(s.prepared["txid"].as_str().unwrap())?
                .is_none()
        );
        assert_reserved(&s)?;
    }
    Ok(())
}
#[test]
fn replacement_capacity_failure_rolls_back_without_releasing_or_superseding_old_intent()
-> Result<()> {
    let s = setup(Outcome::Timeout)?;
    let second = alternative(&s, "200000", None, "100000000", None)?;
    let limited = Store::open(&s.config.database, Some(json!({"max_reports":1})))?;
    assert!(
        limited
            .save_wallet_replacement(s.prepared["txid"].as_str().unwrap(), &second)
            .is_err()
    );
    assert_eq!(s.store.wallet_transactions(None)?.len(), 1);
    assert!(
        s.store
            .wallet_delivery(s.prepared["txid"].as_str().unwrap())?
            .is_none()
    );
    assert_reserved(&s)?;
    Ok(())
}

#[test]
fn additive_delivery_schema_reopen_preserves_legacy_frozen_payload_status_and_reservations()
-> Result<()> {
    let s = setup(Outcome::Timeout)?;
    s.store
        .mark_wallet_transaction(s.prepared["txid"].as_str().unwrap(), "submitted")?;
    let before_rows = s.store.wallet_transactions(None)?;
    let before_reserved = s.store.reserved_inputs()?;
    let db = rusqlite::Connection::open(&s.config.database)?;
    let raw_before: (String, String) =
        db.query_row("SELECT payload,status FROM wallet_transactions", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    // Model a preview-6 database that predates the additive delivery table.
    db.execute_batch("DROP TABLE wallet_deliveries")?;
    drop(db);
    let upgraded = Store::open(&s.config.database, None)?;
    assert_eq!(upgraded.wallet_transactions(None)?, before_rows);
    assert_eq!(upgraded.reserved_inputs()?, before_reserved);
    assert!(
        upgraded
            .wallet_delivery(s.prepared["txid"].as_str().unwrap())?
            .is_none()
    );
    let db = rusqlite::Connection::open(&s.config.database)?;
    let raw_after: (String, String) =
        db.query_row("SELECT payload,status FROM wallet_transactions", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    assert_eq!(raw_before, raw_after);
    assert!(s.rpc.submitted.lock().unwrap().is_empty());
    Ok(())
}
