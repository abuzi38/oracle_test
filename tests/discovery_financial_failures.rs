//! Read-only fault injection at the wallet/reward boundaries of real discovery.
use anyhow::{Result, bail};
use oracle_node::{
    chain::{
        Chain,
        rpc::{self, Rpc},
    },
    config::{Config, now},
    daemon::Daemon,
    wallet::Wallet,
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
fn hash(n: u64) -> String {
    format!("{n:064x}")
}
struct Fixture {
    tx: Value,
    bad_tx: Value,
    txid: String,
    entry: Value,
    bad_body: AtomicBool,
    utxo_outage: AtomicBool,
}
impl Rpc for Fixture {
    fn call(&self, method: &str, p: &Value) -> Result<Value> {
        Ok(match method {
            "getInfo" => json!({"isSynced":true,"isUtxoIndexed":true}),
            "getBlockDagInfo" => json!({"networkName":"kaspa-mainnet","pastMedianTime":now()*1000}),
            "getVirtualChainFromBlock" => {
                if p["startHash"] == hash(1) {
                    json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[hash(2)],"acceptedTransactionIds":[{"acceptingBlockHash":hash(2),"acceptedTransactionIds":[self.txid]}]})
                } else {
                    json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[],"acceptedTransactionIds":[]})
                }
            }
            "getBlock" => {
                let tx = if self.bad_body.load(Ordering::Relaxed) {
                    &self.bad_tx
                } else {
                    &self.tx
                };
                json!({"block":{"verboseData":{"hash":hash(2),"selectedParentHash":hash(1),"isChainBlock":true},"header":{"timestamp":now()*1000,"blueScore":10},"transactions":[tx]}})
            }
            "getUtxosByAddresses" => {
                if self.utxo_outage.load(Ordering::Relaxed) {
                    bail!("synthetic wallet UTXO outage")
                }
                json!({"entries":[self.entry]})
            }
            _ => bail!("unexpected RPC {method}; signing and submission forbidden"),
        })
    }
}
fn setup(root: &Path, wallet: bool) -> Result<(Daemon, Arc<Fixture>)> {
    let wallet_path = root.join("synthetic-wallet.json");
    let key = if wallet {
        Wallet::new(&wallet_path).init()?["node_key"]
            .as_str()
            .unwrap()
            .to_owned()
    } else {
        "1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f".into()
    };
    let script = json!({"version":0,"scriptPublicKey":format!("20{key}ac")});
    let mut tx = json!({"version":0,"mass":"0","inputs":[{"previousOutpoint":{"transactionId":hash(55),"index":0},"signatureScript":"","sequence":"0","sigOpCount":1}],"outputs":[{"amount":"100000","scriptPublicKey":script}],"lockTime":"0","subnetworkId":"00".repeat(20),"gas":"0","payload":""});
    let native: kaspa_consensus_core::tx::Transaction =
        rpc::to_native_transaction(&tx)?.try_into()?;
    let txid = native.id().to_string();
    tx["verboseData"] = json!({"transactionId":txid,"hash":txid,"computeMass":0,"blockHash":hash(2),"blockTime":now()*1000});
    let mut bad_tx = tx.clone();
    bad_tx["inputs"][0]["previousOutpoint"] = json!({"transactionId":hash(70),"index":3});
    let entry = json!({"outpoint":{"transactionId":txid,"index":0},"utxoEntry":{"amount":"100000","scriptPublicKey":script,"isCoinbase":false,"blockDaaScore":"100"}});
    let rpc = Arc::new(Fixture {
        tx,
        bad_tx,
        txid,
        entry,
        bad_body: AtomicBool::new(false),
        utxo_outage: AtomicBool::new(false),
    });
    let config = Config::from_value(
        &json!({"network":"kaspa-mainnet","database":root.join("state.sqlite3"),"wallet":wallet_path,"compiler":concat!(env!("CARGO_MANIFEST_DIR"),"/bin/silverc"),"start_block":hash(1)}),
        root,
    )?;
    let node = Daemon::new(
        config.clone(),
        Chain::new(rpc.clone(), &config.compiler),
        false,
    )?;
    Ok((node, rpc))
}
#[test]
fn wallet_rpc_failure_keeps_cursor_and_all_state_then_recovers_without_signing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (mut node, rpc) = setup(root.path(), true)?;
    let before = node.store.recovery_snapshot()?;
    rpc.utxo_outage.store(true, Ordering::Relaxed);
    let error = node.discover(now()).unwrap_err();
    assert!(format!("{error:#}").contains("discovery phase: wallet_delta"));
    assert_eq!(node.store.recovery_snapshot()?, before);
    rpc.utxo_outage.store(false, Ordering::Relaxed);
    assert_eq!(node.discover(now())?, 0);
    assert_eq!(node.store.get_cursor()?, Some(hash(2)));
    assert_eq!(node.store.wallet_cells()?.len(), 1);
    assert_eq!(node.store.counts()?["reports"], 0);
    assert!(node.store.wallet_transactions(None)?.is_empty());
    Ok(())
}
#[test]
fn reward_identity_failure_discards_candidate_cache_and_recovers_from_fresh_bytes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (mut node, rpc) = setup(root.path(), false)?;
    let head = json!({"payment_id":hash(70),"job_txid":hash(70),"paid_keys":[],"closed":false,"utxo":{"outpoint":{"transactionId":hash(70),"index":3}}});
    node.store.set_cursor(&hash(0))?;
    node.store.apply_scan(&json!({"cursor":hash(1),"scan_anchors":[hash(1)],"accepted_txids":[hash(70)],"reward_updates":[{"payment_id":hash(70),"txid":hash(70),"anchor":hash(1),"previous":null,"next":head}]}))?;
    let before = node.store.recovery_snapshot()?;
    rpc.bad_body.store(true, Ordering::Relaxed);
    let error = node.discover(now()).unwrap_err();
    assert!(format!("{error:#}").contains("discovery phase: reward_tracking"));
    assert!(
        format!("{error:#}").contains("accepted payment transaction ID differs"),
        "{error:#}"
    );
    assert_eq!(node.store.recovery_snapshot()?, before);
    rpc.bad_body.store(false, Ordering::Relaxed);
    assert_eq!(node.discover(now())?, 0);
    assert_eq!(node.store.get_cursor()?, Some(hash(2)));
    assert_eq!(node.store.reward_head(&hash(70))?, Some(head));
    assert!(node.store.reward_claims()?.is_empty());
    assert!(node.store.wallet_transactions(None)?.is_empty());
    Ok(())
}

#[test]
fn accepted_scan_refreshes_an_existing_wallet_observation_without_blocking_discovery() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let (mut node, rpc) = setup(root.path(), true)?;
    // A prior wallet refresh observed the same output before its new accepting
    // block. Its identity stays fixed while acceptance DAA changes.
    let mut stored = rpc.entry.clone();
    stored["asset"] = json!("kas");
    stored["utxoEntry"]["blockDaaScore"] = json!("0");
    node.store.import_wallet_cells(&[stored])?;
    assert_eq!(node.store.get_cursor()?, Some(hash(1)));
    assert_eq!(node.discover(now())?, 0);
    assert_eq!(node.store.get_cursor()?, Some(hash(2)));
    let cells = node.store.wallet_cells()?;
    assert_eq!(cells.len(), 1);
    assert_eq!(cells[0]["utxoEntry"]["blockDaaScore"], "100");
    assert_eq!(node.store.counts()?["reports"], 0);
    assert!(node.store.wallet_transactions(None)?.is_empty());
    Ok(())
}
