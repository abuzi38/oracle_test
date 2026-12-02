use anyhow::{Result, bail};
use oracle_node::{
    chain::{
        Chain,
        contracts::{TOKEN_ID, address, spk, token_program},
        rpc::Rpc,
    },
    storage::Store,
    wallet::state::{WalletState, funding_addresses, pushes, token_hints},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Arc, Mutex},
};
const KEY: &str = "1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f";
fn id(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}
struct MockRpc {
    entries: Mutex<Vec<Value>>,
}
impl Rpc for MockRpc {
    fn call(&self, method: &str, _: &Value) -> Result<Value> {
        match method {
            "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
            "getBlockDagInfo" => Ok(
                json!({"networkName":"kaspa-mainnet","pastMedianTime":oracle_node::config::now()*1000}),
            ),
            "getUtxosByAddresses" => Ok(json!({"entries":self.entries.lock().unwrap().clone()})),
            _ => bail!("unexpected RPC {method}"),
        }
    }
}
fn setup(entries: Vec<Value>) -> (WalletState, Chain, Store) {
    let ordinary = hex::decode(format!("20{KEY}ac")).unwrap();
    let wallet = WalletState::from_identity(
        json!({"network":"kaspa-mainnet","node_key":KEY,"address":address(&ordinary).unwrap()}),
    )
    .unwrap();
    let compiler = std::env::var_os("ORACLE_NODE_COMPILER")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| concat!(env!("CARGO_MANIFEST_DIR"), "/bin/silverc").into());
    let chain = Chain::new(
        Arc::new(MockRpc {
            entries: Mutex::new(entries),
        }),
        &compiler,
    );
    let store = Store::open(Path::new(":memory:"), None).unwrap();
    (wallet, chain, store)
}
fn ordinary_cell(n: u8, amount: u64) -> Value {
    json!({"outpoint":{"transactionId":id(n),"index":0},"utxoEntry":{"amount":amount.to_string(),"blockDaaScore":"100","isCoinbase":false,"scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{KEY}ac")}},"asset":"kas"})
}
fn token_cell(n: u8, amount: u64) -> Value {
    json!({"outpoint":{"transactionId":id(n),"index":0},"utxoEntry":{"amount":"10000000","blockDaaScore":"100","isCoinbase":false,"covenantId":TOKEN_ID,"scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(spk(&token_program(amount,&hex::decode(KEY).unwrap(),0).unwrap()))}},"asset":"soluni504e","amount_raw":amount.to_string()})
}
fn push(out: &mut Vec<u8>, value: &[u8]) {
    if value.len() <= 75 {
        out.push(value.len() as u8);
    } else if value.len() <= 255 {
        out.extend([76, value.len() as u8]);
    } else {
        out.push(77);
        out.extend((value.len() as u16).to_le_bytes());
    }
    out.extend(value);
}
fn token_tx(amount: i64) -> Value {
    let args = vec![
        amount.to_le_bytes().to_vec(),
        hex::decode(KEY).unwrap(),
        vec![0],
        vec![0],
        vec![0; 32],
        vec![0; 32],
        vec![1; 64],
        hex::decode("79c71c23").unwrap(),
        token_program(123, &[7; 32], 0).unwrap(),
    ];
    let mut witness = vec![];
    for a in args {
        push(&mut witness, &a);
    }
    json!({"inputs":[{"signatureScript":hex::encode(witness)}],"outputs":[{"amount":"10000000","scriptPublicKey":token_cell(1,amount.unsigned_abs())["utxoEntry"]["scriptPublicKey"],"covenant":{"covenantId":TOKEN_ID}}]})
}
#[test]
fn token_hints_require_reviewed_witness_and_exact_output_program() {
    let tx = token_tx(424242);
    assert_eq!(token_hints(&tx, KEY).unwrap(), vec![(0, "424242".into())]);
    let mut forged = tx.clone();
    forged["outputs"][0]["scriptPublicKey"]["scriptPublicKey"] = json!("aabb");
    assert!(token_hints(&forged, KEY).unwrap().is_empty());
    let mut forged = tx;
    let mut script = hex::decode(forged["inputs"][0]["signatureScript"].as_str().unwrap()).unwrap();
    *script.last_mut().unwrap() ^= 1;
    forged["inputs"][0]["signatureScript"] = json!(hex::encode(script));
    assert!(token_hints(&forged, KEY).unwrap().is_empty());
    assert!(token_hints(&token_tx(-123), KEY).unwrap().is_empty());
}
#[test]
fn witness_parser_rejects_executable_truncated_and_oversized_scripts() {
    assert_eq!(
        pushes(&[0, 81, 96, 79]).unwrap(),
        vec![vec![], vec![1], vec![16], vec![0x81]]
    );
    for script in [
        vec![0xac],
        vec![76],
        vec![77, 1],
        vec![78, 255, 255, 255, 255],
        vec![2, 1],
        vec![0; 33],
        vec![0; 65537],
    ] {
        assert!(pushes(&script).is_err());
    }
}
#[test]
fn current_ordinary_funds_require_live_owned_noncoinbase_and_no_covenant() {
    let valid = ordinary_cell(1, 123);
    let mut coinbase = ordinary_cell(2, 99);
    coinbase["utxoEntry"]["isCoinbase"] = json!(true);
    let mut lineage = ordinary_cell(3, 99);
    lineage["utxoEntry"]["covenantId"] = json!(id(4));
    let (w, c, s) = setup(vec![valid.clone(), coinbase, lineage]);
    assert_eq!(w.current(&c, &s, &BTreeSet::new()).unwrap(), vec![valid]);
    assert!(
        w.current(&c, &s, &BTreeSet::from([(id(1), 0)]))
            .unwrap()
            .is_empty()
    );
    let b = w.balance(&c, &s, &BTreeSet::new()).unwrap();
    assert_eq!(b["kas_atomic"], "123");
    assert_eq!(b["soluni504e_atomic"], "0");
    assert_eq!(b["token_history_complete"], false);
}
#[test]
fn token_cache_is_not_spendable_until_live_amount_script_and_lineage_match() {
    let cell = token_cell(1, 500);
    let (w, c, s) = setup(vec![cell.clone()]);
    s.import_wallet_cells(std::slice::from_ref(&cell)).unwrap();
    assert_eq!(
        w.current(&c, &s, &BTreeSet::new()).unwrap(),
        vec![cell.clone()]
    );
    let mut forged = cell.clone();
    forged["utxoEntry"]["covenantId"] = json!(id(9));
    let (w, c, s) = setup(vec![forged]);
    s.import_wallet_cells(std::slice::from_ref(&cell)).unwrap();
    assert!(w.current(&c, &s, &BTreeSet::new()).unwrap().is_empty());
    let mut forged = cell.clone();
    forged["utxoEntry"]["amount"] = json!("9999999");
    let (w, c, s) = setup(vec![forged]);
    s.import_wallet_cells(&[cell]).unwrap();
    assert!(w.current(&c, &s, &BTreeSet::new()).unwrap().is_empty());
}
#[test]
fn deltas_keep_recovery_hint_for_receive_spent_within_batch() {
    let tx = token_tx(500);
    let receive = json!({"txid":id(1),"transaction":tx});
    let spend = json!({"txid":id(2),"transaction":{"inputs":[{"previousOutpoint":{"transactionId":id(1),"index":0}}],"outputs":[]}});
    let (w, c, s) = setup(vec![]);
    let delta = w.deltas(&c, &s, &[receive, spend]).unwrap();
    assert_eq!(delta["hints"].as_array().unwrap().len(), 1);
    assert!(delta["upserts"].as_array().unwrap().is_empty());
    assert_eq!(delta["local_effect"], true);
}
#[test]
fn deltas_match_live_utxo_and_record_spends() {
    let cell = token_cell(1, 500);
    let (w, c, s) = setup(vec![cell.clone()]);
    let event = json!({"txid":id(1),"transaction":token_tx(500)});
    let d = w.deltas(&c, &s, &[event]).unwrap();
    assert_eq!(d["upserts"], json!([cell.clone()]));
    s.import_wallet_cells(&[cell]).unwrap();
    let spend = json!({"txid":id(2),"transaction":{"inputs":[{"previousOutpoint":{"transactionId":id(1),"index":0}}],"outputs":[]}});
    let d = w.deltas(&c, &s, &[spend]).unwrap();
    assert_eq!(d["spent"], json!([{"transactionId":id(1),"index":0}]));
    assert_eq!(d["local_effect"], true);
}
#[test]
fn revalidation_detects_duplicate_and_conflicting_recovery_proofs() {
    let cell = token_cell(1, 500);
    let (w, c, _) = setup(vec![cell.clone()]);
    assert_eq!(
        w.revalidate(&c, std::slice::from_ref(&cell)).unwrap(),
        vec![cell.clone()]
    );
    let mut conflict = cell.clone();
    conflict["amount_raw"] = json!("501");
    assert!(w.revalidate(&c, &[cell.clone(), conflict]).is_err());
    let (w, c, _) = setup(vec![cell.clone(), cell.clone()]);
    assert!(w.revalidate(&c, &[cell]).is_err());
}
#[test]
fn covenant_carriers_never_supply_ordinary_funding_addresses() {
    let mut c = ordinary_cell(1, 100);
    c["utxoEntry"]["covenantId"] = json!(id(9));
    assert_eq!(
        funding_addresses(&[c], "ordinary").unwrap(),
        vec!["ordinary"]
    );
}
#[test]
fn duplicate_current_utxos_fail_closed() {
    let cell = ordinary_cell(1, 1);
    let (w, c, s) = setup(vec![cell.clone(), cell]);
    assert!(w.current(&c, &s, &BTreeSet::new()).is_err());
}
#[test]
fn receipt_covenants_are_not_ordinary_spendable_wallet_funds() {
    let mut cell = ordinary_cell(1, 50000000);
    cell["utxoEntry"]["covenantId"] = json!(id(9));
    cell["utxoEntry"]["scriptPublicKey"] =
        json!({"version":0,"scriptPublicKey":hex::encode(spk(&[0x42;32]))});
    let (w, c, s) = setup(vec![cell.clone()]);
    assert!(w.current(&c, &s, &BTreeSet::new()).unwrap().is_empty());
    s.import_wallet_cells(&[cell]).unwrap();
    assert!(w.current(&c, &s, &BTreeSet::new()).is_err());
}
#[test]
fn real_native_transfer_witness_discovers_received_and_change_token_amounts() {
    use oracle_node::wallet::Wallet;
    let dir = tempfile::tempdir().unwrap();
    let wallet = Wallet::new(&dir.path().join("wallet.json"));
    let info = wallet.init().unwrap();
    let key = info["node_key"].as_str().unwrap();
    let ordinary = json!({"outpoint":{"transactionId":id(10),"index":0},"utxoEntry":{"amount":"5000000000","blockDaaScore":"0","isCoinbase":false,"scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{key}ac")}}});
    let token = json!({"outpoint":{"transactionId":id(11),"index":0},"amount_raw":"700000000000","utxoEntry":{"amount":"100000000","blockDaaScore":"0","isCoinbase":false,"covenantId":TOKEN_ID,"scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(spk(&token_program(700000000000,&hex::decode(key).unwrap(),0).unwrap()))}}});
    let prepared=wallet.call("send-token",json!({"node_key":key,"recipient":info["address"],"amount_raw":"300000000000","token_utxos":[token],"funding_utxos":[ordinary],"fee_rate_milli":"1000","max_fee_sompi":"10000000"})).unwrap();
    assert_eq!(prepared["vm_checked"], true);
    let hints = token_hints(&prepared["transaction"], key).unwrap();
    assert_eq!(hints.len(), 2);
    assert_eq!(
        hints
            .iter()
            .map(|(_, n)| n.parse::<u64>().unwrap())
            .sum::<u64>(),
        700000000000
    );
}
