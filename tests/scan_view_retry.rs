//! One authoritative scan per tick; journal rollback precedes replacement ingestion.
use anyhow::{Context, Result, bail};
use oracle_node::{
    chain::{Chain, Reorganization, ScanViewChanged, rpc::Rpc},
    config::{Config, now},
    daemon::Daemon,
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
fn hash(n: u64) -> String {
    format!("{n:064x}")
}
#[derive(Clone)]
enum View {
    Selected,
    Membership(Value),
    Transport,
    GroupsMissing,
    WrongParent,
    BodyMissing,
    Reorg,
    Unchanged,
    RaceBadTimestamp,
    RaceBadScore,
    RaceBadIdentity,
    ProofArrays(Value, Value),
}
struct State {
    views: VecDeque<View>,
    active: View,
    starts: Vec<String>,
}
struct Fixture {
    state: Mutex<State>,
    replacement: bool,
    notification_waits: AtomicUsize,
}
impl Fixture {
    fn new(views: impl IntoIterator<Item = View>, replacement: bool) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                views: views.into_iter().collect(),
                active: View::Selected,
                starts: vec![],
            }),
            replacement,
            notification_waits: AtomicUsize::new(0),
        })
    }
    fn starts(&self) -> Vec<String> {
        self.state.lock().unwrap().starts.clone()
    }
}
impl Rpc for Fixture {
    fn chain_event_cursor(&self) -> Option<u64> {
        Some(0)
    }
    fn wait_for_chain_change(&self, _observed: u64, _timeout: Duration) -> bool {
        self.notification_waits.fetch_add(1, Ordering::SeqCst);
        true
    }
    fn call(&self, method: &str, p: &Value) -> Result<Value> {
        let mut state = self.state.lock().unwrap();
        Ok(match method {
            "getInfo" => json!({"isSynced":true,"isUtxoIndexed":true}),
            "getBlockDagInfo" => json!({"networkName":"kaspa-mainnet","pastMedianTime":now()*1000}),
            "getVirtualChainFromBlock" => {
                let start = p["startHash"].as_str().context("start missing")?.to_owned();
                state.starts.push(start);
                state.active = state
                    .views
                    .pop_front()
                    .context("unexpected extra scan attempt")?;
                if matches!(state.active, View::Transport) {
                    bail!("synthetic transport disconnect");
                }
                if let View::ProofArrays(removed, added) = &state.active {
                    return Ok(
                        json!({"removedChainBlockHashes":removed,"addedChainBlockHashes":added,"acceptedTransactionIds":[]}),
                    );
                }
                if matches!(state.active, View::Unchanged) {
                    return Ok(
                        json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[],"acceptedTransactionIds":[]}),
                    );
                }
                let anchor = hash(if self.replacement { 3 } else { 2 });
                let removed = if matches!(state.active, View::Reorg) {
                    vec![hash(2)]
                } else {
                    vec![]
                };
                let groups = if matches!(state.active, View::GroupsMissing | View::Reorg) {
                    vec![]
                } else {
                    vec![
                        json!({"acceptingBlockHash":anchor,"acceptedTransactionIds":if matches!(state.active,View::BodyMissing){vec![hash(44)]}else{vec![]}}),
                    ]
                };
                json!({"removedChainBlockHashes":removed,"addedChainBlockHashes":[anchor],"acceptedTransactionIds":groups})
            }
            "getBlock" => {
                let id = p["hash"].as_str().context("hash missing")?;
                let mut membership = match &state.active {
                    View::Membership(value) => value.clone(),
                    View::RaceBadTimestamp | View::RaceBadScore | View::RaceBadIdentity => {
                        json!(false)
                    }
                    _ => json!(true),
                };
                if matches!(state.active, View::Reorg) {
                    membership = json!(id != hash(2));
                }
                // Ancestor metadata remains independently valid during recovery.
                if id == hash(1) {
                    membership = json!(true);
                }
                let parent = if matches!(state.active, View::WrongParent) {
                    hash(99)
                } else if id == hash(1) {
                    hash(0)
                } else {
                    hash(1)
                };
                let mut block = json!({"verboseData":{"hash":id,"selectedParentHash":parent,"isChainBlock":membership},"header":{"timestamp":now()*1000,"blueScore":10},"transactions":[]});
                if matches!(state.active, View::RaceBadTimestamp) {
                    block["header"].as_object_mut().unwrap().remove("timestamp");
                }
                if matches!(state.active, View::RaceBadScore) {
                    block["header"]["blueScore"] = json!("invalid");
                }
                if matches!(state.active, View::RaceBadIdentity) {
                    block["verboseData"]["hash"] = json!(hash(99));
                }
                if membership == "missing" {
                    block["verboseData"]
                        .as_object_mut()
                        .unwrap()
                        .remove("isChainBlock");
                }
                json!({"block":block})
            }
            _ => bail!("unexpected fixture RPC: {method}"),
        })
    }
}
fn daemon(root: &std::path::Path, rpc: Arc<Fixture>) -> Result<Daemon> {
    let config = Config::from_value(
        &json!({"network":"kaspa-mainnet","database":root.join("state.sqlite3"),"wallet":root.join("absent-wallet.json"),"compiler":concat!(env!("CARGO_MANIFEST_DIR"),"/bin/silverc"),"poll_seconds":5,"start_block":hash(1)}),
        root,
    )?;
    Daemon::new(config.clone(), Chain::new(rpc, &config.compiler), true)
}
#[test]
fn authoritative_snapshot_commits_even_after_live_membership_changes() -> Result<()> {
    for membership in [json!(false), Value::Null, json!("missing")] {
        let root = tempfile::tempdir()?;
        let rpc = Fixture::new([View::Membership(membership)], false);
        let mut node = daemon(root.path(), rpc.clone())?;
        assert_eq!(node.tick()?["discovery_error"], false);
        assert_eq!(node.store.get_cursor()?, Some(hash(2)));
        assert_eq!(rpc.starts(), vec![hash(1)]);
        assert!(!root.path().join("absent-wallet.json").exists());
    }
    Ok(())
}
#[test]
fn transport_and_immutable_failures_preserve_complete_journal_without_retry() -> Result<()> {
    for view in [
        View::Transport,
        View::GroupsMissing,
        View::WrongParent,
        View::BodyMissing,
        View::RaceBadTimestamp,
        View::RaceBadScore,
        View::RaceBadIdentity,
    ] {
        let root = tempfile::tempdir()?;
        let rpc = Fixture::new([view, View::Selected], false);
        let mut node = daemon(root.path(), rpc.clone())?;
        let before = node.store.recovery_snapshot()?;
        assert_eq!(node.tick()?["discovery_error"], true);
        assert_eq!(rpc.starts(), vec![hash(1)]);
        assert_eq!(node.store.recovery_snapshot()?, before);
        assert_eq!(node.next_scan_delay()?, Duration::from_secs(5));
        assert_eq!(node.tick()?["discovery_error"], false);
        assert_eq!(node.store.get_cursor()?, Some(hash(2)));
    }
    Ok(())
}
#[test]
fn verified_reorg_rewinds_once_then_next_tick_ingests_replacement() -> Result<()> {
    let root = tempfile::tempdir()?;
    let rpc = Fixture::new([View::Reorg, View::Membership(json!(false))], true);
    let mut node = daemon(root.path(), rpc.clone())?;
    node.store.set_cursor(&hash(0))?;
    node.store
        .apply_scan(&json!({"cursor":hash(1),"scan_anchors":[hash(1)]}))?;
    let ancestor = node.store.recovery_snapshot()?;
    node.store
        .apply_scan(&json!({"cursor":hash(2),"scan_anchors":[hash(2)]}))?;
    node.discover(now())?;
    assert_eq!(rpc.starts(), vec![hash(2)]);
    assert_eq!(node.store.recovery_snapshot()?, ancestor);
    assert_eq!(node.next_scan_delay()?, Duration::ZERO);
    node.discover(now())?;
    assert_eq!(rpc.starts(), vec![hash(2), hash(1)]);
    assert_eq!(node.store.get_cursor()?, Some(hash(3)));
    Ok(())
}
#[test]
fn changed_reorg_snapshot_is_typed() -> Result<()> {
    let rpc = Fixture::new([View::Reorg], true);
    let chain = Chain::new(rpc, std::path::Path::new("/unused/compiler"));
    let old = Reorganization {
        cursor: hash(2),
        removed: vec![hash(2)],
        added: vec![hash(3)],
        ancestor: hash(99),
    };
    assert!(
        chain
            .validate_reorg(&old)
            .unwrap_err()
            .is::<ScanViewChanged>()
    );
    Ok(())
}
#[test]
fn disappeared_reorg_proof_preserves_state_until_next_tick() -> Result<()> {
    let root = tempfile::tempdir()?;
    let rpc = Fixture::new([View::Reorg, View::Unchanged, View::Unchanged], true);
    let mut node = daemon(root.path(), rpc.clone())?;
    node.store.set_cursor(&hash(0))?;
    node.store
        .apply_scan(&json!({"cursor":hash(1),"scan_anchors":[hash(1)]}))?;
    node.store
        .apply_scan(&json!({"cursor":hash(2),"scan_anchors":[hash(2)],"local_effect":true}))?;
    let before = node.store.recovery_snapshot()?;
    let status = node.tick()?;
    assert_eq!(status["discovery_error"], false);
    assert_eq!(status["discovery_more"], true);
    assert_eq!(status["discovery_failure"], Value::Null);
    assert_eq!(node.next_scan_delay()?, Duration::ZERO);
    assert_eq!(rpc.starts(), vec![hash(2), hash(2)]);
    assert_eq!(node.store.recovery_snapshot()?, before);
    let status = node.tick()?;
    assert_eq!(status["discovery_error"], false);
    assert_eq!(status["discovery_more"], false);
    assert_eq!(node.next_scan_delay()?, Duration::from_secs(5));
    assert_eq!(rpc.starts(), vec![hash(2), hash(2), hash(2)]);
    assert_eq!(node.store.recovery_snapshot()?, before);
    Ok(())
}
#[test]
fn malformed_reorg_proof_never_authorizes_recovery() -> Result<()> {
    for (removed, added) in [
        (Value::Null, json!([hash(3)])),
        (json!([]), json!(["invalid-hash"])),
        (json!([hash(2), hash(2)]), json!([hash(3)])),
    ] {
        let rpc = Fixture::new([View::ProofArrays(removed, added)], true);
        let chain = Chain::new(rpc, std::path::Path::new("/unused/compiler"));
        let old = Reorganization {
            cursor: hash(2),
            removed: vec![hash(2)],
            added: vec![hash(3)],
            ancestor: hash(1),
        };
        assert!(
            !chain
                .validate_reorg(&old)
                .unwrap_err()
                .is::<ScanViewChanged>()
        );
    }
    Ok(())
}
