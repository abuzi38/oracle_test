//! Fresh bootstrap is bounded observation; persisted cursors remain caller-owned.
use anyhow::{Context, Result, bail};
use oracle_node::{
    chain::{Chain, rpc::Rpc},
    config::now,
    storage::Store,
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
fn hash(n: u64) -> String {
    format!("{n:064x}")
}
#[derive(Clone, Copy, Debug)]
enum Fault {
    None,
    Missing(u64),
    Cycle(u64),
    MalformedParent(u64),
    Unselected(u64),
    WrongIdentity(u64),
}
struct Fixture {
    fault: Fault,
    calls: Mutex<Vec<(String, Value)>>,
}
impl Fixture {
    fn new(fault: Fault) -> Arc<Self> {
        Arc::new(Self {
            fault,
            calls: Mutex::new(vec![]),
        })
    }
    fn calls(&self, method: &str) -> Vec<Value> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == method)
            .map(|(_, p)| p.clone())
            .collect()
    }
}
impl Rpc for Fixture {
    fn call(&self, method: &str, p: &Value) -> Result<Value> {
        self.calls.lock().unwrap().push((method.into(), p.clone()));
        Ok(match method {
            "getInfo" => json!({"isSynced":true,"isUtxoIndexed":true}),
            "getBlockDagInfo" => json!({"networkName":"kaspa-mainnet","pastMedianTime":now()*1000}),
            "getSelectedTipHash" => json!({"selectedTipHash":hash(100)}),
            "getBlock" => {
                let id = p["hash"].as_str().context("hash missing")?;
                let n = u64::from_str_radix(id, 16)?;
                if matches!(self.fault,Fault::Missing(v)if v==n) {
                    bail!("fixture pruned block body/header");
                }
                let parent = if matches!(self.fault,Fault::MalformedParent(v)if v==n) {
                    "invalid-parent".into()
                } else if matches!(self.fault,Fault::Cycle(v)if v==n) {
                    hash(n)
                } else {
                    hash(n.checked_sub(1).context("unexpected genesis query")?)
                };
                let selected = !matches!(self.fault,Fault::Unselected(v)if v==n);
                let identity = if matches!(self.fault,Fault::WrongIdentity(v)if v==n) {
                    hash(999)
                } else {
                    id.to_owned()
                };
                json!({"block":{"verboseData":{"hash":identity,"selectedParentHash":parent,"isChainBlock":selected},"header":{"timestamp":now()*1000,"blueScore":n},"transactions":[]}})
            }
            "getVirtualChainFromBlock" => {
                let start =
                    u64::from_str_radix(p["startHash"].as_str().context("start missing")?, 16)?;
                let anchors = ((start + 1)..=100).map(hash).collect::<Vec<_>>();
                let groups = anchors
                    .iter()
                    .map(|a| json!({"acceptingBlockHash":a,"acceptedTransactionIds":[]}))
                    .collect::<Vec<_>>();
                json!({"removedChainBlockHashes":[],"addedChainBlockHashes":anchors,"acceptedTransactionIds":groups})
            }
            _ => bail!("unexpected RPC {method}"),
        })
    }
}
fn chain(rpc: Arc<Fixture>) -> Chain {
    Chain::new(rpc, Path::new("/unused/compiler"))
}
#[test]
fn fresh_bootstrap_walks_64_selected_parents_checks_ancestor_and_replays_ordered_prefix()
-> Result<()> {
    let rpc = Fixture::new(Fault::None);
    let mut c = chain(rpc.clone());
    let first = c.scan_events(None)?;
    let blocks = rpc.calls("getBlock");
    let headers = blocks
        .iter()
        .filter(|p| p["includeTransactions"] == false)
        .collect::<Vec<_>>();
    assert_eq!(
        headers.len(),
        65,
        "64 parent steps plus final ancestor membership check"
    );
    assert_eq!(
        headers
            .iter()
            .take(65)
            .map(|p| p["hash"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>(),
        (36..=100).rev().map(hash).collect::<Vec<_>>()
    );
    assert_eq!(rpc.calls("getSelectedTipHash").len(), 1);
    assert_eq!(
        rpc.calls("getVirtualChainFromBlock")[0]["startHash"],
        hash(36)
    );
    assert_eq!(first.anchors, (37..=68).map(hash).collect::<Vec<_>>());
    assert_eq!(first.cursor, hash(68));
    assert!(first.more);
    assert_eq!(first.details[0]["previous_anchor"], hash(36));
    assert!(first.events.is_empty());
    for pair in first.details.windows(2) {
        assert_eq!(pair[1]["previous_anchor"], pair[0]["anchor"]);
    }
    let second = c.scan_events(Some(&first.cursor))?;
    assert_eq!(second.anchors, (69..=100).map(hash).collect::<Vec<_>>());
    assert_eq!(second.cursor, hash(100));
    assert!(second.more, "full batch requests bounded follow-up");
    let last = c.scan_events(Some(&second.cursor))?;
    assert!(last.anchors.is_empty());
    assert!(!last.more);
    assert_eq!(
        rpc.calls("getSelectedTipHash").len(),
        1,
        "existing cursors must never bootstrap again"
    );
    Ok(())
}
#[test]
fn explicit_persisted_cursor_bypasses_bootstrap_and_is_never_committed_by_scanner() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::open(&root.path().join("existing.sqlite3"), None)?;
    store.set_cursor(&hash(90))?;
    let before = store.recovery_snapshot()?;
    let rpc = Fixture::new(Fault::Missing(100));
    let mut c = chain(rpc.clone());
    let scan = c.scan_events(store.get_cursor()?.as_deref());
    assert!(
        scan.is_err(),
        "pruned final block must not produce partial progress"
    );
    assert!(rpc.calls("getSelectedTipHash").is_empty());
    assert!(
        rpc.calls("getBlock")
            .iter()
            .all(|p| { u64::from_str_radix(p["hash"].as_str().unwrap(), 16).unwrap() > 90 }),
        "persisted cursor must not trigger parent bootstrap"
    );
    assert_eq!(
        rpc.calls("getVirtualChainFromBlock")[0]["startHash"],
        hash(90)
    );
    assert_eq!(store.recovery_snapshot()?, before);
    Ok(())
}
#[test]
fn malformed_pruned_unselected_or_wrong_identity_bootstrap_fails_before_replay() -> Result<()> {
    for fault in [
        Fault::Missing(90),
        Fault::Cycle(90),
        Fault::MalformedParent(90),
        Fault::WrongIdentity(90),
        Fault::Unselected(36),
        Fault::Missing(36),
    ] {
        let rpc = Fixture::new(fault);
        let mut c = chain(rpc.clone());
        assert!(
            c.scan_events(None).is_err(),
            "fault {fault:?} must stop bootstrap"
        );
        assert!(
            rpc.calls("getVirtualChainFromBlock").is_empty(),
            "fault {fault:?} must not start replay"
        );
        assert!(
            rpc.calls("getBlock").len() <= 65,
            "bootstrap must remain bounded"
        );
    }
    Ok(())
}
#[test]
fn explicit_valid_cursor_replays_without_tip_bootstrap_and_checks_fresh_headers() -> Result<()> {
    let rpc = Fixture::new(Fault::None);
    let mut c = chain(rpc.clone());
    let scan = c.scan_events(Some(&hash(95)))?;
    assert_eq!(scan.cursor, hash(100));
    assert_eq!(scan.anchors, (96..=100).map(hash).collect::<Vec<_>>());
    assert!(rpc.calls("getSelectedTipHash").is_empty());
    assert_eq!(
        rpc.calls("getBlock")
            .iter()
            .filter(|p| p["includeTransactions"] == false)
            .count(),
        0
    );
    assert!(
        rpc.calls("getBlock")
            .iter()
            .all(|p| u64::from_str_radix(p["hash"].as_str().unwrap(), 16).unwrap() > 95)
    );
    Ok(())
}

#[test]
fn bootstrap_walk_tolerates_tip_reorg_before_authoritative_snapshot() -> Result<()> {
    let rpc = Fixture::new(Fault::Unselected(90));
    let first = chain(rpc).scan_events(None)?;
    assert_eq!(first.cursor, hash(68));
    Ok(())
}
