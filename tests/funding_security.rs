//! Synthetic wallet execution and independent SQLite writers; no live wallet/RPC.
use anyhow::Result;
use oracle_node::{storage::Store, wallet::Wallet};
use serde_json::json;
use std::sync::{Arc, Barrier};
#[test]
fn independent_writers_cannot_reserve_the_same_input_and_restart_keeps_winner() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    Store::open(&path, None)?;
    let barrier = Arc::new(Barrier::new(2));
    let threads=(0..2).map(|n|{let path=path.clone();let barrier=barrier.clone();std::thread::spawn(move||{
        let store=Store::open(&path,None).unwrap();let payload=json!({"txid":format!("{n:02x}").repeat(32),"inputs":[{"txid":"11".repeat(32),"index":0}]});
        barrier.wait();store.save_wallet_transaction(&payload,"prepared").is_ok()
    })}).collect::<Vec<_>>();
    let wins = threads
        .into_iter()
        .map(|t| t.join().unwrap())
        .filter(|won| *won)
        .count();
    assert_eq!(wins, 1);
    let store = Store::open(&path, None)?;
    assert_eq!(store.reserved_inputs()?.len(), 1);
    assert_eq!(store.wallet_transactions(None)?.len(), 1);
    Ok(())
}
#[test]
fn wallet_transfer_uses_actual_mass_fee_and_supports_more_than_twenty_inputs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let wallet = Wallet::new(&dir.path().join("synthetic-wallet.json"));
    let info = wallet.init()?;
    let key = info["node_key"].as_str().unwrap();
    let funding=(0..21).map(|n|json!({"outpoint":{"transactionId":format!("{n:02x}").repeat(32),"index":0},"utxoEntry":{"amount":"100000000","blockDaaScore":"100","isCoinbase":false,"scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{key}ac")}}})).collect::<Vec<_>>();
    let request = json!({"node_key":key,"recipient":info["address"],"amount_raw":"100000000","funding_utxos":funding,"fee_rate_milli":"1200","max_fee_sompi":"10000000"});
    let mut prepared = wallet.call("send-kas", request.clone())?;
    oracle_node::wallet::operator::attach_input_proofs(&mut prepared, &request)?;
    oracle_node::wallet::operator::validate_prepared(&prepared)?;
    assert_eq!(prepared["vm_checked"], true);
    assert_eq!(prepared["inputs"].as_array().unwrap().len(), 21);
    let fee = prepared["fee_sompi"].as_str().unwrap().parse::<u64>()?;
    let mass = prepared["mass"].as_u64().unwrap();
    assert!(fee >= mass * 1200 / 1000 && fee <= 10_000_000);
    let outputs = prepared["transaction"]["outputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["amount"].as_str().unwrap().parse::<u64>().unwrap())
        .sum::<u64>();
    assert_eq!(outputs + fee, 21 * 100_000_000);
    for field in ["mass", "fee_sompi", "txid"] {
        let mut bad = prepared.clone();
        bad[field] = if field == "mass" {
            json!(1)
        } else if field == "fee_sompi" {
            json!("1")
        } else {
            json!("ff".repeat(32))
        };
        assert!(
            oracle_node::wallet::operator::validate_prepared(&bad).is_err(),
            "{field}"
        );
    }
    let mut bad = prepared.clone();
    bad["transaction"]["inputs"][0]["signatureScript"] = json!("00");
    assert!(oracle_node::wallet::operator::validate_prepared(&bad).is_err());
    let mut confirmed = prepared.clone();
    confirmed["status"] = json!("confirmed");
    oracle_node::wallet::operator::validate_prepared(&confirmed)?;
    let mut wrong_proof = prepared.clone();
    wrong_proof["input_utxos"][0]["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"] = json!("51");
    assert!(oracle_node::wallet::operator::validate_prepared(&wrong_proof).is_err());
    let mut wrong_compute = prepared.clone();
    wrong_compute["transaction"]["inputs"][0]["computeBudget"] = json!(0);
    assert!(oracle_node::wallet::operator::validate_prepared(&wrong_compute).is_err());
    let mut too_cheap = request.clone();
    too_cheap["max_fee_sompi"] = json!("1");
    assert!(wallet.call("send-kas", too_cheap).is_err());
    let mut conflicting = request;
    conflicting["funding_utxos"][1] = conflicting["funding_utxos"][0].clone();
    assert!(wallet.call("send-kas", conflicting).is_err());
    Ok(())
}

#[test]
fn native_registration_and_withdrawal_reuse_real_signed_lock_outputs() -> Result<()> {
    use oracle_node::chain::contracts::{TOKEN_ID, spk, token_program};
    use oracle_node::wallet::operator::{attach_input_proofs, validate_prepared};
    let dir = tempfile::tempdir()?;
    let wallet = Wallet::new(&dir.path().join("synthetic-wallet.json"));
    let info = wallet.init()?;
    let key = info["node_key"].as_str().unwrap();
    let key_bytes = hex::decode(key)?;
    let funding = json!({"outpoint":{"transactionId":"11".repeat(32),"index":0},"utxoEntry":{"amount":"1000000000","blockDaaScore":"100","isCoinbase":false,"scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{key}ac")}}});
    let token = json!({"outpoint":{"transactionId":"22".repeat(32),"index":0},"amount_raw":"800000000000","utxoEntry":{"amount":"100000000","blockDaaScore":"100","isCoinbase":false,"covenantId":TOKEN_ID,"scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(spk(&token_program(800000000000,&key_bytes,0)?))}}});
    let registration = json!({"node_key":key,"network_id":hex::encode(oracle_node::governance::network_id("kaspa-mainnet")),"amount_raw":"700000000000","funding_utxos":[funding],"token_utxos":[token],"fee_rate_milli":"1200","max_fee_sompi":"10000000"});
    let mut locked = wallet.call("stake-v5-register", registration.clone())?;
    attach_input_proofs(&mut locked, &registration)?;
    validate_prepared(&locked)?;
    let output = |index: usize| {
        let o = &locked["transaction"]["outputs"][index];
        json!({"outpoint":{"transactionId":locked["txid"],"index":index},"utxoEntry":{"amount":o["amount"],"blockDaaScore":"101","isCoinbase":false,"scriptPublicKey":o["scriptPublicKey"],"covenantId":o["covenant"]["covenantId"]}})
    };
    let mut stake = locked["stake_state"].clone();
    stake["gate"] = output(0);
    stake["token"] = output(1);
    let withdrawal = json!({"node_key":key,"network_id":registration["network_id"],"stake":stake,"funding_utxos":[output(3)],"fee_rate_milli":"1200","max_fee_sompi":"10000000"});
    let mut returned = wallet.call("stake-v5-withdraw", withdrawal.clone())?;
    attach_input_proofs(&mut returned, &withdrawal)?;
    validate_prepared(&returned)?;
    assert_eq!(returned["vm_checked"], true);
    assert_eq!(
        returned["transaction"]["outputs"][0]["scriptPublicKey"]["scriptPublicKey"],
        hex::encode(spk(&token_program(700000000000, &key_bytes, 0)?))
    );
    assert_eq!(
        returned["transaction"]["outputs"][1]["amount"],
        locked["transaction"]["outputs"][0]["amount"]
    );
    Ok(())
}
