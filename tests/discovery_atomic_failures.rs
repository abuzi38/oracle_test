//! Accepted discovery commits complete Fifty2 batches, rejecting unsupported
//! public candidates without touching wallets, reservations or network sends.
#[path = "support/fifty_job.rs"]
mod fifty_job;
use anyhow::{Result, bail};
use oracle_node::{
    chain::{Chain, rpc::Rpc},
    config::{Config, now},
    daemon::Daemon,
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
fn h(n: u64) -> String {
    format!("{n:064x}")
}
struct Consensus {
    body: Mutex<Value>,
    ids: Vec<String>,
    methods: Mutex<Vec<String>>,
}
impl Rpc for Consensus {
    fn call(&self, m: &str, p: &Value) -> Result<Value> {
        self.methods.lock().unwrap().push(m.into());
        Ok(match m {
            "getInfo" => json!({"isSynced":true,"isUtxoIndexed":true}),
            "getBlockDagInfo" => json!({"networkName":"kaspa-mainnet","pastMedianTime":now()*1000}),
            "getVirtualChainFromBlock" if p["startHash"] == h(1) => {
                json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[h(2)],"acceptedTransactionIds":[{"acceptingBlockHash":h(2),"acceptedTransactionIds":self.ids}]})
            }
            "getVirtualChainFromBlock" => {
                json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[],"acceptedTransactionIds":[]})
            }
            "getBlock" => json!({"block":*self.body.lock().unwrap()}),
            _ => bail!("unexpected RPC {m}; no signing or submission allowed"),
        })
    }
}
fn consensus(count: u8, legacy: bool) -> Result<Arc<Consensus>> {
    let mut txs = Vec::new();
    let mut ids = Vec::new();
    if legacy {
        let (mut tx, _) = fifty_job::job(now(), 90)?;
        // Unsupported payload candidate has an honest transaction identity and must
        // not trigger any old compiler, wallet or signing route.
        tx["payload"] = json!(hex::encode(b"{\"profile\":\"oracle-fifty-atomic/1\"}"));
        let native: kaspa_consensus_core::tx::Transaction =
            oracle_node::chain::rpc::to_native_transaction(&tx)?.try_into()?;
        let id = native.id().to_string();
        tx["verboseData"]["transactionId"] = json!(id);
        tx["verboseData"]["hash"] = json!(id);
        txs.push(tx);
        ids.push(id);
    }
    for n in 1..=count {
        let (tx, id) = fifty_job::job(now(), n)?;
        txs.push(tx);
        ids.push(id);
    }
    Ok(Arc::new(Consensus {
        body: Mutex::new(
            json!({"verboseData":{"hash":h(2),"selectedParentHash":h(1),"isChainBlock":true},"header":{"timestamp":now()*1000,"blueScore":10,"daaScore":500000002},"transactions":txs}),
        ),
        ids,
        methods: Mutex::new(vec![]),
    }))
}
fn daemon(root: &Path, rpc: Arc<Consensus>, capacity: u64) -> Result<Daemon> {
    let cfg = Config::from_value(
        &json!({"database":root.join("state.sqlite3"),"wallet":root.join("never-created-wallet.json"),"start_block":h(1),"storage":{"max_jobs":capacity}}),
        root,
    )?;
    Daemon::new(cfg.clone(), Chain::new(rpc, &cfg.compiler), true)
}
#[test]
fn unsupported_legacy_candidate_does_not_poison_fifty2_in_the_same_batch() -> Result<()> {
    let root = tempfile::tempdir()?;
    let rpc = consensus(1, true)?;
    let mut d = daemon(root.path(), rpc.clone(), 4)?;
    d.discover(now())?;
    assert_eq!(d.store.get_cursor()?, Some(h(2)));
    assert_eq!(d.store.fifty_jobs()?.len(), 1);
    assert_eq!(
        d.store.fifty_jobs()?[0]["record"]["manifest"]["profile"],
        "oracle-fifty-atomic/2"
    );
    assert!(d.store.jobs()?.is_empty());
    assert!(d.store.wallet_transactions(None)?.is_empty());
    assert!(d.store.reserved_inputs()?.is_empty());
    assert!(!root.path().join("never-created-wallet.json").exists());
    assert!(
        !rpc.methods
            .lock()
            .unwrap()
            .iter()
            .any(|m| m == "submitTransaction" || m == "getUtxosByAddresses")
    );
    Ok(())
}
#[test]
fn capacity_failure_rolls_back_whole_batch_then_restart_recovers() -> Result<()> {
    let root = tempfile::tempdir()?;
    let rpc = consensus(2, false)?;
    {
        let mut d = daemon(root.path(), rpc.clone(), 1)?;
        let before = d.store.recovery_snapshot()?;
        let error = d.discover(now()).unwrap_err();
        assert!(format!("{error:#}").contains("active job capacity"));
        assert_eq!(d.store.recovery_snapshot()?, before);
    }
    let mut d = daemon(root.path(), rpc, 2)?;
    assert_eq!(d.store.get_cursor()?, Some(h(1)));
    d.discover(now())?;
    assert_eq!(d.store.fifty_jobs()?.len(), 2);
    assert_eq!(d.store.get_cursor()?, Some(h(2)));
    d.discover(now())?;
    assert_eq!(d.store.fifty_jobs()?.len(), 2);
    Ok(())
}
#[test]
fn rejected_acceptance_header_retains_state_and_recovers_fresh_view() -> Result<()> {
    let root = tempfile::tempdir()?;
    let rpc = consensus(1, false)?;
    rpc.body.lock().unwrap()["header"]["daaScore"] = json!(0);
    let mut d = daemon(root.path(), rpc.clone(), 4)?;
    let before = d.store.recovery_snapshot()?;
    assert!(d.discover(now()).is_err());
    assert_eq!(d.store.recovery_snapshot()?, before);
    rpc.body.lock().unwrap()["header"]["daaScore"] = json!(500000002);
    d.discover(now())?;
    assert_eq!(d.store.fifty_jobs()?.len(), 1);
    assert_eq!(d.store.get_cursor()?, Some(h(2)));
    Ok(())
}
