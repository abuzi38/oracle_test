//! Submission proves every actual input against fresh direct consensus state.
use anyhow::{Result, bail};
use oracle_node::{
    chain::{Chain, contracts::spk, rpc::Rpc},
    wallet::operator::{attach_input_proofs, validate_inputs},
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
const KEY: &str = "1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f";
fn id(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}
fn cell(n: u8, p2sh: bool) -> Value {
    json!({"outpoint":{"transactionId":id(n),"index":n%3},"utxoEntry":{"amount":"100000000","blockDaaScore":"100","isCoinbase":false,"scriptPublicKey":{"version":0,"scriptPublicKey":if p2sh{hex::encode(spk(&[n,1,2,3]))}else{format!("20{KEY}ac")}},"covenantId":if p2sh{json!(id(99))}else{Value::Null}}})
}
fn prepared(cells: &[Value]) -> Value {
    json!({"txid":id(10),"inputs":cells.iter().map(|c|json!({"txid":c["outpoint"]["transactionId"],"index":c["outpoint"]["index"]})).collect::<Vec<_>>(),"transaction":{"inputs":cells.iter().map(|c|json!({"previousOutpoint":c["outpoint"],"signatureScript":"00"})).collect::<Vec<_>>(),"outputs":[]}})
}
struct Fixture {
    rows: Vec<Value>,
    synced: bool,
    indexed: bool,
    network: &'static str,
    offset_ms: i64,
    calls: Mutex<Vec<String>>,
}
impl Rpc for Fixture {
    fn call(&self, method: &str, _request: &Value) -> Result<Value> {
        self.calls.lock().unwrap().push(method.into());
        match method {
            "getInfo" => Ok(json!({"isSynced":self.synced,"isUtxoIndexed":self.indexed})),
            "getBlockDagInfo" => Ok(
                json!({"networkName":self.network,"pastMedianTime":((oracle_node::config::now()*1000) as i64+self.offset_ms).to_string()}),
            ),
            "getUtxosByAddresses" => Ok(json!({"entries":self.rows})),
            _ => bail!("unexpected RPC method; tests must never submit"),
        }
    }
}
fn fixture(rows: Vec<Value>) -> Fixture {
    Fixture {
        rows,
        synced: true,
        indexed: true,
        network: "kaspa-mainnet",
        offset_ms: 0,
        calls: Mutex::new(vec![]),
    }
}
fn chain(f: Fixture) -> (Chain, Arc<Fixture>) {
    let rpc = Arc::new(f);
    (
        Chain::new(rpc.clone(), Path::new("not-needed-for-input-verification")),
        rpc,
    )
}
fn attach_all() -> (Value, Vec<Value>) {
    let funding = cell(1, false);
    let token = cell(2, true);
    let gate = cell(3, true);
    let request = json!({"funding_utxos":[funding.clone()],"token_utxos":[token.clone()],"registration_utxos":[gate.clone()]});
    let cells = vec![gate, token, funding];
    let mut p = prepared(&cells);
    attach_input_proofs(&mut p, &request).unwrap();
    (p, cells)
}
#[test]
fn all_actual_inputs_keep_complete_ordered_proofs_across_wallet_operations() {
    let (p, cells) = attach_all();
    assert_eq!(p["input_utxos"], json!(cells));
    assert_eq!(p["input_addresses"].as_array().unwrap().len(), 3);
    let (c, rpc) = chain(fixture(cells));
    validate_inputs(&c, &p).unwrap();
    assert_eq!(
        *rpc.calls.lock().unwrap(),
        vec!["getInfo", "getBlockDagInfo", "getUtxosByAddresses"]
    );
}
#[test]
fn actual_token_or_registration_input_cannot_be_omitted_from_snapshot() {
    let (p, cells) = attach_all();
    for missing in 0..cells.len() {
        let mut kept = cells.clone();
        kept.remove(missing);
        let request = json!({"funding_utxos":kept});
        let mut fresh = prepared(&cells);
        assert!(attach_input_proofs(&mut fresh, &request).is_err());
        let mut damaged = p.clone();
        damaged["input_utxos"] = request["funding_utxos"].clone();
        let (c, _) = chain(fixture(cells.clone()));
        assert!(validate_inputs(&c, &damaged).is_err());
    }
}
#[test]
fn empty_input_and_proof_lists_are_rejected() {
    let (p, cells) = attach_all();
    let (c, _) = chain(fixture(cells));
    for key in ["inputs", "input_utxos", "input_addresses"] {
        let mut bad = p.clone();
        bad[key] = json!([]);
        assert!(validate_inputs(&c, &bad).is_err(), "{key}");
    }
    let mut empty = prepared(&[]);
    assert!(attach_input_proofs(&mut empty, &json!({})).is_err());
    let mut bad = p;
    bad["transaction"]["inputs"] = json!([]);
    assert!(validate_inputs(&c, &bad).is_err());
}
#[test]
fn duplicate_actual_inputs_and_duplicate_proofs_fail_closed() {
    let (p, cells) = attach_all();
    let mut duplicates = prepared(&[cells[0].clone(), cells[0].clone()]);
    assert!(attach_input_proofs(&mut duplicates, &json!({"funding_utxos":cells})).is_err());
    let (c, _) = chain(fixture(cells));
    let mut duplicate_proofs = p.clone();
    duplicate_proofs["input_utxos"][1] = duplicate_proofs["input_utxos"][0].clone();
    assert!(validate_inputs(&c, &duplicate_proofs).is_err());
    let mut extra = p;
    let proof = extra["input_utxos"][0].clone();
    extra["input_utxos"].as_array_mut().unwrap().push(proof);
    assert!(validate_inputs(&c, &extra).is_err());
}
#[test]
fn conflicting_or_invalid_candidate_proofs_are_rejected() {
    let cell = cell(1, false);
    let mut p = prepared(std::slice::from_ref(&cell));
    let mut conflict = cell.clone();
    conflict["utxoEntry"]["amount"] = json!("1");
    assert!(
        attach_input_proofs(
            &mut p,
            &json!({"funding_utxos":[cell.clone()],"token_utxos":[conflict]})
        )
        .is_err()
    );
    let mut bad = cell;
    bad["outpoint"]["index"] = json!(4294967296u64);
    assert!(attach_input_proofs(&mut p, &json!({"funding_utxos":[bad]})).is_err());
}
#[test]
fn prepared_identity_must_match_the_signed_transaction_input() {
    let (p, cells) = attach_all();
    for key in ["transactionId", "index"] {
        let mut bad = p.clone();
        bad["transaction"]["inputs"][0]["previousOutpoint"][key] = if key == "index" {
            json!(999)
        } else {
            json!(id(77))
        };
        let (c, _) = chain(fixture(cells.clone()));
        assert!(validate_inputs(&c, &bad).is_err());
        let mut raw = bad;
        assert!(attach_input_proofs(&mut raw, &json!({"funding_utxos":cells})).is_err());
    }
}
#[test]
fn changed_or_missing_or_coinbase_live_input_is_rejected() {
    let (p, cells) = attach_all();
    for key in [
        "amount",
        "blockDaaScore",
        "covenantId",
        "scriptPublicKey",
        "isCoinbase",
    ] {
        let mut changed = cells.clone();
        changed[0]["utxoEntry"][key] = match key {
            "amount" => json!("1"),
            "blockDaaScore" => json!("101"),
            "covenantId" => json!(id(66)),
            "scriptPublicKey" => json!({"version":0,"scriptPublicKey":"00"}),
            _ => json!(true),
        };
        let (c, _) = chain(fixture(changed));
        assert!(validate_inputs(&c, &p).is_err(), "{key}");
    }
    let mut missing = cells;
    missing.remove(1);
    let (c, _) = chain(fixture(missing));
    assert!(validate_inputs(&c, &p).is_err());
}
#[test]
fn duplicate_live_entries_are_rejected_even_if_other_inputs_match() {
    let (p, mut cells) = attach_all();
    cells.push(cells[0].clone());
    let (c, _) = chain(fixture(cells));
    assert!(validate_inputs(&c, &p).is_err());
}
#[test]
fn stale_unsynced_nonindexed_or_wrong_network_consensus_stops_before_utxo_query() {
    let (p, cells) = attach_all();
    for reason in ["stale", "future", "sync", "index", "network"] {
        let mut f = fixture(cells.clone());
        match reason {
            "stale" => f.offset_ms = -601000,
            "future" => f.offset_ms = 121000,
            "sync" => f.synced = false,
            "index" => f.indexed = false,
            _ => f.network = "kaspa-testnet-10",
        };
        let (c, rpc) = chain(f);
        assert!(validate_inputs(&c, &p).is_err(), "{reason}");
        assert!(
            !rpc.calls
                .lock()
                .unwrap()
                .iter()
                .any(|m| m == "getUtxosByAddresses")
        );
    }
}
#[test]
fn public_input_addresses_must_be_bounded_mainnet_addresses() {
    let (p, cells) = attach_all();
    for addresses in [
        json!([]),
        json!(["kaspatest:bad"]),
        json!([null]),
        json!(vec!["kaspa:x"; 25]),
    ] {
        let mut bad = p.clone();
        bad["input_addresses"] = addresses;
        let (c, _) = chain(fixture(cells.clone()));
        assert!(validate_inputs(&c, &bad).is_err());
    }
}

#[test]
fn stake_preparation_rejects_wrong_owner_network_amount_or_supplied_program() {
    use oracle_node::wallet::operator::validate_request;
    let (chain, rpc) = chain(fixture(vec![]));
    let request = json!({"node_key":KEY,"network_id":hex::encode(oracle_node::governance::network_id("kaspa-mainnet")),"amount_raw":"700000000000"});
    validate_request(&chain, KEY, "stake-v5-register", &request).unwrap();
    for (field, value) in [
        ("node_key", json!("22".repeat(32))),
        ("network_id", json!("00".repeat(32))),
        ("amount_raw", json!("0")),
        ("redeem_script_hex", json!("51")),
    ] {
        let mut bad = request.clone();
        bad[field] = value;
        assert!(validate_request(&chain, KEY, "stake-v5-register", &bad).is_err());
    }
    for old in [
        "register",
        "withdraw",
        "governance-register",
        "governance-answer",
    ] {
        assert!(validate_request(&chain, KEY, old, &request).is_err());
    }
    assert!(rpc.calls.lock().unwrap().is_empty());
}
