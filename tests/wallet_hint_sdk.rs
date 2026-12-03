//! Accepted output hints must agree with independently serialized SDK UTXOs.
use anyhow::{Context, Result, bail};
use kaspa_consensus_core::tx::{ScriptPublicKey, TransactionOutpoint, UtxoEntry};
use oracle_node::{
    chain::{Chain, contracts::address, rpc::Rpc},
    storage::Store,
    wallet::state::WalletState,
};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};

const KEY: &str = "11b4946aa58be4ba5097416496632a296df38c9f51bd05e033084d3eaba4b873";
fn hash(byte: u8) -> String {
    format!("{byte:02x}").repeat(32)
}
fn sdk_ordinary(index: u32) -> Result<Value> {
    sdk_ordinary_at(&hash(10), index, 100_000_000)
}
fn sdk_ordinary_at(txid: &str, index: u32, amount: u64) -> Result<Value> {
    let script = ScriptPublicKey::new(0, hex::decode(format!("20{KEY}ac"))?.into());
    let entry = kaspa_rpc_core::RpcUtxosByAddressesEntry {
        address: None,
        outpoint: TransactionOutpoint::new(txid.parse()?, index).into(),
        utxo_entry: UtxoEntry::new(amount, script, 123456, false, None).into(),
    };
    // Start from the official SDK serializer, independently of wallet builders.
    let mut row = serde_json::to_value(entry)?;
    assert_eq!(row["utxoEntry"].get("covenantId"), Some(&Value::Null));
    // DirectRpc normalizes SDK script encoding and numeric wire fields.
    let utxo = &mut row["utxoEntry"];
    let encoded = hex::decode(utxo["scriptPublicKey"].as_str().context("SDK script")?)?;
    utxo["scriptPublicKey"] = json!({
        "version":u16::from_be_bytes(encoded[..2].try_into()?),
        "scriptPublicKey":hex::encode(&encoded[2..])
    });
    for field in ["amount", "blockDaaScore"] {
        utxo[field] = utxo[field]
            .as_u64()
            .context("SDK numeric field")?
            .to_string()
            .into();
    }
    Ok(row)
}
struct SdkRpc(Vec<Value>);
impl Rpc for SdkRpc {
    fn call(&self, method: &str, _: &Value) -> Result<Value> {
        match method {
            "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
            "getBlockDagInfo" => Ok(json!({"networkName":"kaspa-mainnet",
                "pastMedianTime":oracle_node::config::now()*1000})),
            "getUtxosByAddresses" => Ok(json!({"entries":self.0})),
            _ => bail!("SDK hint fixture forbids signing/submission: {method}"),
        }
    }
}
fn commit_delta(store: &Store, delta: &Value, anchor: u8) -> Result<()> {
    store.apply_scan(&json!({
        "cursor":hash(anchor),"scan_anchors":[hash(anchor)],
        "wallet_upserts":delta["upserts"],"wallet_spent":delta["spent"],
        "wallet_hints":delta["hints"],"local_effect":delta["local_effect"]
    }))
}

#[test]
fn sdk_null_ordinary_receive_replay_advances_cursor_and_keeps_distinct_outputs() -> Result<()> {
    let entries = vec![sdk_ordinary(0)?, sdk_ordinary(1)?];
    let script = entries[0]["utxoEntry"]["scriptPublicKey"].clone();
    let wallet = WalletState::from_identity(json!({
        "network":"kaspa-mainnet","node_key":KEY,
        "address":address(&hex::decode(format!("20{KEY}ac"))?)?
    }))?;
    let chain = Chain::new(Arc::new(SdkRpc(entries.clone())), Path::new("/unused"));
    let store = Store::open(Path::new(":memory:"), None)?;
    let event = json!({"txid":hash(10),"transaction":{
        "inputs":[],"outputs":[
            {"amount":"100000000","scriptPublicKey":script,"covenant":null},
            {"amount":"100000000","scriptPublicKey":script,"covenant":null}
        ]
    }});
    let first = wallet.deltas(&chain, &store, std::slice::from_ref(&event))?;
    assert_eq!(first["upserts"].as_array().unwrap().len(), 2);
    commit_delta(&store, &first, 1)?;
    assert_eq!(store.get_cursor()?, Some(hash(1)));
    let stored = store.wallet_cells()?;
    assert_eq!(stored.len(), 2);
    for (index, cell) in stored.iter().enumerate() {
        assert_eq!(cell["outpoint"]["index"], index);
        assert_eq!(cell["utxoEntry"].get("covenantId"), Some(&Value::Null));
        assert_eq!(cell["utxoEntry"], entries[index]["utxoEntry"]);
    }
    // Reacceptance generates fresh production hints for existing SDK-null cells.
    let replay = wallet.deltas(&chain, &store, &[event])?;
    assert_eq!(replay["hints"].as_array().unwrap().len(), 2);
    commit_delta(&store, &replay, 2)?;
    assert_eq!(store.get_cursor()?, Some(hash(2)));
    assert_eq!(store.wallet_cells()?, stored);
    Ok(())
}

#[test]
fn sdk_null_concrete_change_output_three_commits_production_hint() -> Result<()> {
    const TXID: &str = "b32c5aeb1aa3692c682edb4e3763d7b6227575cdd1d78af1e59015f721670c37";
    const AMOUNT: u64 = 4_556_494_200;
    let row = sdk_ordinary_at(TXID, 3, AMOUNT)?;
    let wallet = WalletState::from_identity(json!({
        "network":"kaspa-mainnet","node_key":KEY,
        "address":address(&hex::decode(format!("20{KEY}ac"))?)?
    }))?;
    let chain = Chain::new(Arc::new(SdkRpc(vec![row.clone()])), Path::new("/unused"));
    let store = Store::open(Path::new(":memory:"), None)?;
    let mut stored = row.clone();
    stored["asset"] = "kas".into();
    store.import_wallet_cells(std::slice::from_ref(&stored))?;
    store.set_cursor(&hash(1))?;
    // This models the reported outpoint, owner and amount, not the fetched full
    // transaction. The first three outputs are synthetic non-owned placeholders.
    let ignored = json!({"amount":"1","scriptPublicKey":{
        "version":0,"scriptPublicKey":"51"},"covenant":null});
    let event = json!({"txid":TXID,"transaction":{"inputs":[],"outputs":[
        ignored,ignored,ignored,
        {"amount":AMOUNT.to_string(),"scriptPublicKey":row["utxoEntry"]["scriptPublicKey"],
         "covenant":null}
    ]}});
    let delta = wallet.deltas(&chain, &store, &[event])?;
    assert_eq!(delta["hints"].as_array().unwrap().len(), 1);
    assert_eq!(delta["hints"][0]["outpoint"], row["outpoint"]);
    assert_eq!(delta["hints"][0]["utxoEntry"]["amount"], AMOUNT.to_string());
    assert_eq!(
        delta["hints"][0]["utxoEntry"].get("covenantId"),
        Some(&Value::Null)
    );
    commit_delta(&store, &delta, 2)?;
    assert_eq!(store.get_cursor()?, Some(hash(2)));
    assert_eq!(store.wallet_cells()?, vec![stored]);
    Ok(())
}
