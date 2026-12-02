#[path = "support/attested_job.rs"]
mod attested_job;
// Offline recovery regressions through the real daemon discovery transaction.
// Observe mode creates neither a wallet nor an API/signing/publication attempt.
use anyhow::{Result, bail};
use oracle_node::{
    chain::{Chain, RetryableJobValidation, rpc::Rpc},
    config::{Config, now},
    daemon::Daemon,
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

fn hash(n: u64) -> String {
    format!("{n:064x}")
}
fn compiler() -> PathBuf {
    std::env::var_os("ORACLE_NODE_COMPILER")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/bin/silverc")))
}
struct Consensus {
    parent: String,
    anchor: String,
    block: Value,
    ids: Vec<String>,
    entries: Vec<Value>,
    fail_utxos: AtomicBool,
    methods: Mutex<Vec<String>>,
}
impl Rpc for Consensus {
    fn call(&self, method: &str, request: &Value) -> Result<Value> {
        self.methods.lock().unwrap().push(method.into());
        Ok(match method {
            "getInfo" => json!({"isSynced":true,"isUtxoIndexed":true}),
            "getBlockDagInfo" => json!({"networkName":"kaspa-mainnet","pastMedianTime":now()*1000}),
            "getVirtualChainFromBlock" => {
                if request["startHash"] == self.parent {
                    json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[self.anchor],"acceptedTransactionIds":[{"acceptingBlockHash":self.anchor,"acceptedTransactionIds":self.ids}]})
                } else if request["startHash"] == self.anchor {
                    json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[],"acceptedTransactionIds":[]})
                } else {
                    bail!("unexpected synthetic scan cursor")
                }
            }
            "getBlock" if request["hash"] == self.anchor => json!({"block":self.block}),
            "getUtxosByAddresses" => {
                if self.fail_utxos.swap(false, Ordering::SeqCst) {
                    bail!("synthetic UTXO outage")
                }
                json!({"entries":self.entries})
            }
            _ => bail!("unexpected RPC {method}; no external access is allowed"),
        })
    }
}
impl Consensus {
    fn new(jobs: usize, malformed: bool) -> Result<Arc<Self>> {
        let time = now();
        let mut transactions = vec![];
        let mut entries = vec![];
        let mut ids = vec![];
        if malformed {
            let (_, mut tx, _, _) = attested_job::job(time, 99, &compiler())?;
            tx["payload"] = json!("4f4a4f4202ff");
            tx.as_object_mut().unwrap().remove("verboseData");
            let native: kaspa_consensus_core::tx::Transaction =
                oracle_node::chain::rpc::to_native_transaction(&tx)?.try_into()?;
            let id = native.id().to_string();
            tx["verboseData"] = json!({"transactionId":id,"hash":id,"computeMass":0,"blockHash":hash(2),"blockTime":time*1000});
            transactions.push(tx);
            ids.push(id);
        }
        for n in 0..jobs {
            let (_, tx, id, rows) = attested_job::job(time, 100 + n as u64, &compiler())?;
            entries.extend(rows);
            transactions.push(tx);
            ids.push(id);
        }
        Ok(Arc::new(Self {
            parent: hash(1),
            anchor: hash(2),
            block: json!({"verboseData":{"hash":hash(2),"selectedParentHash":hash(1),"isChainBlock":true},"header":{"timestamp":time*1000,"blueScore":10},"transactions":transactions}),
            ids,
            entries,
            fail_utxos: AtomicBool::new(false),
            methods: Mutex::new(vec![]),
        }))
    }
    fn assert_no_financial_rpc(&self) {
        assert!(self.methods.lock().unwrap().iter().all(|method| matches!(
            method.as_str(),
            "getInfo"
                | "getBlockDagInfo"
                | "getVirtualChainFromBlock"
                | "getBlock"
                | "getUtxosByAddresses"
        )));
    }
}
fn daemon(root: &Path, rpc: Arc<Consensus>, compiler: &Path, max_jobs: u64) -> Result<Daemon> {
    let config = Config::from_value(
        &json!({"network":"kaspa-mainnet","database":root.join("state.sqlite3"),
        "wallet":root.join("never-created-wallet.json"),"compiler":compiler,"start_block":hash(1),"storage":{"max_jobs":max_jobs}}),
        root,
    )?;
    Daemon::new(config, Chain::new(rpc, compiler), true)
}
fn assert_no_outputs(daemon: &Daemon) -> Result<()> {
    let counts = daemon.store.counts()?;
    for key in ["reports", "wallet_transactions", "wallet_cells"] {
        assert_eq!(counts[key], 0, "unexpected {key}");
    }
    for record in daemon.store.jobs()? {
        let id = record["job_id"].as_str().unwrap();
        assert!(daemon.store.collected_round(id, 0)?.is_none());
    }
    assert!(daemon.store.reward_claims()?.is_empty());
    assert_eq!(
        daemon.store.reward_heads()?.len(),
        daemon.store.jobs()?.len()
    );
    Ok(())
}

#[test]
fn compiler_failure_retains_complete_state_then_same_job_recovers() -> Result<()> {
    let root = tempfile::tempdir()?;
    let rpc = Consensus::new(1, false)?;
    let delayed_compiler = root.path().join("compiler-installed-later");
    let mut node = daemon(root.path(), rpc.clone(), &delayed_compiler, 4)?;
    let before = node.store.recovery_snapshot()?;
    let failure = node.discover(now()).unwrap_err();
    assert!(failure.is::<RetryableJobValidation>(), "{failure:#}");
    assert_eq!(node.store.recovery_snapshot()?, before);
    std::os::unix::fs::symlink(compiler(), &delayed_compiler)?;
    assert_eq!(node.discover(now())?, 1);
    assert_eq!(node.store.get_cursor()?, Some(hash(2)));
    assert_eq!(
        node.store.jobs()?[0]["job_id"],
        rpc.ids.last().unwrap().as_str()
    );
    assert_no_outputs(&node)?;
    assert!(!root.path().join("never-created-wallet.json").exists());
    rpc.assert_no_financial_rpc();
    Ok(())
}

#[test]
fn utxo_failure_survives_restart_and_replay_does_not_duplicate_jobs() -> Result<()> {
    let root = tempfile::tempdir()?;
    let rpc = Consensus::new(1, false)?;
    rpc.fail_utxos.store(true, Ordering::SeqCst);
    {
        let mut node = daemon(root.path(), rpc.clone(), &compiler(), 4)?;
        let before = node.store.recovery_snapshot()?;
        let failure = node.discover(now()).unwrap_err();
        assert!(failure.is::<RetryableJobValidation>(), "{failure:#}");
        assert_eq!(node.store.recovery_snapshot()?, before);
    }
    {
        let mut node = daemon(root.path(), rpc.clone(), &compiler(), 4)?;
        assert_eq!(node.store.get_cursor()?, Some(hash(1)));
        assert_eq!(node.discover(now())?, 1);
        assert_no_outputs(&node)?;
    }
    let mut node = daemon(root.path(), rpc.clone(), &compiler(), 4)?;
    assert_eq!(node.store.get_cursor()?, Some(hash(2)));
    assert_eq!(node.discover(now())?, 0);
    assert_eq!(node.store.jobs()?.len(), 1);
    assert_no_outputs(&node)?;
    rpc.assert_no_financial_rpc();
    Ok(())
}

#[test]
fn malformed_job_cannot_poison_valid_job_in_the_same_accepted_batch() -> Result<()> {
    let root = tempfile::tempdir()?;
    let rpc = Consensus::new(1, true)?;
    let mut node = daemon(root.path(), rpc.clone(), &compiler(), 4)?;
    assert_eq!(node.discover(now())?, 1);
    assert_eq!(node.store.get_cursor()?, Some(hash(2)));
    assert_eq!(node.store.jobs()?.len(), 1);
    assert_eq!(
        node.store.jobs()?[0]["job_id"],
        rpc.ids.last().unwrap().as_str()
    );
    assert_no_outputs(&node)?;
    rpc.assert_no_financial_rpc();
    Ok(())
}

#[test]
fn sql_capacity_failure_rolls_back_first_job_and_retries_whole_batch_after_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let rpc = Consensus::new(2, false)?;
    {
        let mut node = daemon(root.path(), rpc.clone(), &compiler(), 1)?;
        let before = node.store.recovery_snapshot()?;
        let failure = node.discover(now()).unwrap_err();
        assert!(
            format!("{failure:#}").contains("reward head capacity reached"),
            "{failure:#}"
        );
        assert_eq!(
            node.store.recovery_snapshot()?,
            before,
            "first job and journal changes must roll back together"
        );
        assert_no_outputs(&node)?;
    }
    let mut node = daemon(root.path(), rpc.clone(), &compiler(), 2)?;
    assert_eq!(node.store.get_cursor()?, Some(hash(1)));
    assert!(node.store.jobs()?.is_empty());
    assert_eq!(node.discover(now())?, 2);
    assert_eq!(node.store.get_cursor()?, Some(hash(2)));
    assert_eq!(node.store.jobs()?.len(), 2);
    assert_eq!(node.discover(now())?, 0);
    assert_no_outputs(&node)?;
    rpc.assert_no_financial_rpc();
    Ok(())
}
