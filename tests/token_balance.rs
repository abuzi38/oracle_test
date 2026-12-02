//! Display-only indexer snapshots must be independently checked against local UTXOs.
//! No sockets, private wallet, transaction signing or funding imports are used.
use anyhow::{Result, bail};
use oracle_node::{
    chain::{
        Chain,
        contracts::{TOKEN_ID, address, spk, token_program},
        rpc::Rpc,
    },
    storage::Store,
    wallet::{
        state::WalletState,
        token_index::{Reader, Snapshot, Source},
    },
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Arc, Mutex},
};
const KEY: &str = "1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f";
fn id(n: u8) -> String {
    hex::encode([n; 32])
}
fn token(n: u8, amount: u64) -> Value {
    json!({"asset":"soluni504e","amount_raw":amount.to_string(),"outpoint":{"transactionId":id(n),"index":0},"utxoEntry":{"amount":"100000000","blockDaaScore":"500","isCoinbase":false,"covenantId":TOKEN_ID,"scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(spk(&token_program(amount,&hex::decode(KEY).unwrap(),0).unwrap()))}}})
}
fn candidate(cell: &Value) -> Value {
    let mut c = cell.clone();
    c["utxoEntry"]["amount"] = Value::Null;
    c["utxoEntry"]["blockDaaScore"] = json!("0");
    c
}
struct Local {
    cells: Vec<Value>,
    synced: bool,
}
impl Rpc for Local {
    fn call(&self, method: &str, request: &Value) -> Result<Value> {
        Ok(match method {
            "getInfo" => json!({"isSynced":self.synced,"isUtxoIndexed":true}),
            "getBlockDagInfo" => {
                json!({"networkName":"kaspa-mainnet","pastMedianTime":oracle_node::config::now()*1000,"virtualDaaScore":"501"})
            }
            "getUtxosByAddresses" => {
                let selected: Vec<_> = self
                    .cells
                    .iter()
                    .filter(|c| {
                        let bytes = hex::decode(
                            c["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"]
                                .as_str()
                                .unwrap(),
                        )
                        .unwrap();
                        address(&bytes).is_ok_and(|a| {
                            request["addresses"].as_array().unwrap().contains(&json!(a))
                        })
                    })
                    .cloned()
                    .collect();
                json!({"entries":selected})
            }
            _ => bail!("unexpected RPC; no submissions permitted"),
        })
    }
}
struct Indexes {
    primary: Option<(u128, Vec<Value>)>,
    fallback: Option<(u128, Vec<Value>)>,
    calls: Mutex<Vec<&'static str>>,
}
impl Indexes {
    fn new(primary: Option<(u128, Vec<Value>)>, fallback: Option<(u128, Vec<Value>)>) -> Self {
        Self {
            primary,
            fallback,
            calls: Mutex::new(vec![]),
        }
    }
}
impl Reader for Indexes {
    fn read(&self, source: Source, owner: &str, dag: &Value) -> Result<Snapshot> {
        assert_eq!(owner, KEY);
        assert_eq!(dag["networkName"], "kaspa-mainnet");
        let (label, result) = match source {
            Source::Kasvio => ("kasvio", &self.primary),
            Source::Kascov => ("kascov", &self.fallback),
        };
        self.calls.lock().unwrap().push(label);
        let Some((total, cells)) = result else {
            bail!("untrusted upstream message must never appear in output: secret-url-token");
        };
        Ok(Snapshot {
            total: *total,
            cells: cells.clone(),
        })
    }
}
fn setup(cells: Vec<Value>, synced: bool) -> (WalletState, Chain, Store) {
    let ordinary = hex::decode(format!("20{KEY}ac")).unwrap();
    let wallet = WalletState::from_identity(
        json!({"network":"kaspa-mainnet","node_key":KEY,"address":address(&ordinary).unwrap()}),
    )
    .unwrap();
    (
        wallet,
        Chain::new(
            Arc::new(Local { cells, synced }),
            Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/bin/silverc")),
        ),
        Store::open(Path::new(":memory:"), None).unwrap(),
    )
}
#[test]
fn fresh_database_shows_verified_tokens_without_importing_or_changing_funding() -> Result<()> {
    let first = token(1, 10);
    let second = token(2, 20);
    let mut kas = first.clone();
    kas["asset"] = json!("kas");
    kas.as_object_mut().unwrap().remove("amount_raw");
    kas["outpoint"]["transactionId"] = json!(id(3));
    kas["utxoEntry"]["amount"] = json!("12345");
    kas["utxoEntry"]["covenantId"] = Value::Null;
    kas["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"] = json!(format!("20{KEY}ac"));
    let (wallet, chain, store) = setup(vec![first.clone(), second.clone(), kas], true);
    let reader = Indexes::new(
        Some((30, vec![candidate(&first), candidate(&second)])),
        None,
    );
    let excluded = BTreeSet::from([(id(1), 0)]);
    let result = wallet.balance_with_reader(&chain, &store, &excluded, &reader)?;
    assert_eq!(result["kas_atomic"], "12345");
    assert_eq!(result["soluni504e_atomic"], "20");
    assert_eq!(result["soluni504e_total_atomic"], "30");
    assert_eq!(result["soluni504e_reserved_atomic"], "10");
    assert_eq!(result["known_soluni504e_atomic"], "0");
    assert_eq!(result["token_balance_source"], "kasvio");
    assert_eq!(result["token_history_complete"], false);
    let out = result["outputs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["asset"] == "soluni504e")
        .unwrap();
    assert_eq!(out["utxoEntry"], second["utxoEntry"]);
    assert!(store.wallet_cells()?.is_empty());
    assert!(
        wallet
            .current(&chain, &store, &excluded)?
            .iter()
            .all(|x| x["asset"] != "soluni504e")
    );
    Ok(())
}
#[test]
fn complete_primary_zero_is_terminal_without_fallback() -> Result<()> {
    let (w, c, s) = setup(vec![], true);
    let reader = Indexes::new(Some((0, vec![])), Some((0, vec![])));
    let result = w.balance_with_reader(&c, &s, &BTreeSet::new(), &reader)?;
    assert_eq!(result["soluni504e_atomic"], "0");
    assert_eq!(result["token_balance_available"], true);
    assert_eq!(*reader.calls.lock().unwrap(), vec!["kasvio"]);
    Ok(())
}
#[test]
fn unusable_primary_falls_back_whole_snapshot_and_never_merges() -> Result<()> {
    let real = token(1, 50);
    let (w, c, s) = setup(vec![real.clone()], true);
    let reader = Indexes::new(Some((60, vec![candidate(&real)])), Some((50, vec![real])));
    let result = w.balance_with_reader(&c, &s, &BTreeSet::new(), &reader)?;
    assert_eq!(result["soluni504e_atomic"], "50");
    assert_eq!(result["token_balance_source"], "kascov");
    assert_eq!(*reader.calls.lock().unwrap(), vec!["kasvio", "kascov"]);
    Ok(())
}
#[test]
fn unavailable_sources_report_null_and_keep_local_partial_separate() -> Result<()> {
    let real = token(1, 50);
    let (w, c, s) = setup(vec![real.clone()], true);
    s.import_wallet_cells(&[real])?;
    let reader = Indexes::new(None, None);
    let result = w.balance_with_reader(&c, &s, &BTreeSet::new(), &reader)?;
    assert_eq!(result["soluni504e_atomic"], Value::Null);
    assert_eq!(result["known_soluni504e_atomic"], "50");
    assert_eq!(result["token_balance_available"], false);
    assert_eq!(result["token_balance_source"], Value::Null);
    assert!(result["outputs"].as_array().unwrap().is_empty());
    assert!(!result.to_string().contains("secret-url-token"));
    Ok(())
}
#[test]
fn forged_missing_duplicate_or_wrong_profile_candidates_trigger_fallback() -> Result<()> {
    let real = token(1, 50);
    let mut variants = vec![];
    for (path, value) in [
        ("/asset", json!("kas")),
        ("/amount_raw", json!("0")),
        ("/amount_raw", json!("51")),
        ("/utxoEntry/covenantId", json!(id(8))),
        ("/utxoEntry/isCoinbase", json!(true)),
        ("/utxoEntry/scriptPublicKey/scriptPublicKey", json!("00")),
        ("/utxoEntry/amount", json!("999")),
        ("/outpoint/transactionId", json!(id(8))),
    ] {
        let mut bad = candidate(&real);
        *bad.pointer_mut(path).unwrap() = value;
        variants.push((50, vec![bad]));
    }
    let mut other = real.clone();
    other["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"] =
        json!(hex::encode(spk(&token_program(50, &[7; 32], 0)?)));
    variants.push((50, vec![other]));
    variants.push((100, vec![candidate(&real), candidate(&real)]));
    for primary in variants {
        let (w, c, s) = setup(vec![real.clone()], true);
        let reader = Indexes::new(Some(primary), Some((50, vec![real.clone()])));
        let result = w.balance_with_reader(&c, &s, &BTreeSet::new(), &reader)?;
        assert_eq!(result["token_balance_source"], "kascov");
        assert_eq!(result["soluni504e_atomic"], "50");
    }
    Ok(())
}
#[test]
fn omitted_locally_known_reserved_token_invalidates_claimed_zero() -> Result<()> {
    let real = token(1, 50);
    let (w, c, s) = setup(vec![real.clone()], true);
    s.import_wallet_cells(std::slice::from_ref(&real))?;
    let reader = Indexes::new(Some((0, vec![])), Some((50, vec![real])));
    let result = w.balance_with_reader(&c, &s, &BTreeSet::from([(id(1), 0)]), &reader)?;
    assert_eq!(result["token_balance_source"], "kascov");
    assert_eq!(result["soluni504e_atomic"], "0");
    assert_eq!(result["soluni504e_reserved_atomic"], "50");
    Ok(())
}
#[test]
fn spent_or_duplicate_local_utxo_cannot_authorize_indexer_tokens() -> Result<()> {
    let real = token(1, 50);
    for live in [vec![], vec![real.clone(), real.clone()]] {
        let (w, c, s) = setup(live, true);
        let reader = Indexes::new(
            Some((50, vec![candidate(&real)])),
            Some((50, vec![real.clone()])),
        );
        let result = w.balance_with_reader(&c, &s, &BTreeSet::new(), &reader)?;
        assert_eq!(result["token_balance_available"], false);
        assert_eq!(result["soluni504e_atomic"], Value::Null);
    }
    Ok(())
}
#[test]
fn unsynchronized_local_node_is_rejected_before_any_indexer_request() {
    let (w, c, s) = setup(vec![], false);
    let reader = Indexes::new(Some((0, vec![])), None);
    assert!(
        w.balance_with_reader(&c, &s, &BTreeSet::new(), &reader)
            .is_err()
    );
    assert!(reader.calls.lock().unwrap().is_empty());
}

#[test]
fn current_local_profile_or_ownership_mismatch_rejects_both_indexers() -> Result<()> {
    let real = token(1, 50);
    for (path, value) in [
        ("/utxoEntry/covenantId", json!(id(8))),
        ("/utxoEntry/isCoinbase", json!(true)),
        (
            "/utxoEntry/scriptPublicKey/scriptPublicKey",
            json!(hex::encode(spk(&token_program(50, &[7; 32], 0)?))),
        ),
    ] {
        let mut actual = real.clone();
        *actual.pointer_mut(path).unwrap() = value;
        let (w, c, s) = setup(vec![actual], true);
        let reader = Indexes::new(
            Some((50, vec![candidate(&real)])),
            Some((50, vec![real.clone()])),
        );
        let result = w.balance_with_reader(&c, &s, &BTreeSet::new(), &reader)?;
        assert_eq!(result["soluni504e_atomic"], Value::Null);
        assert_eq!(result["token_balance_available"], false);
    }
    Ok(())
}
