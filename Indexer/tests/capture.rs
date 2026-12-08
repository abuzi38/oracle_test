use anyhow::Result;
use oracle_job_indexer::{
    chain::{CaptureRace, Source},
    store::{JobUpdate, Store},
};
use oracle_node::chain::rpc::Rpc;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

struct Fixture {
    calls: AtomicUsize,
    missing: bool,
}
impl Rpc for Fixture {
    fn call(&self, method: &str, _: &Value) -> Result<Value> {
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let c = "c".repeat(64);
        Ok(match method {
            "getInfo" => json!({"isSynced":true}),
            "getBlockDagInfo" => json!({"networkName":"kaspa-mainnet"}),
            "getVirtualChainFromBlock" => {
                let call = self.calls.fetch_add(1, Ordering::SeqCst);
                if call == 0 {
                    json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[b],"acceptedTransactionIds":[{"acceptingBlockHash":b,"acceptedTransactionIds":[]}]})
                } else {
                    json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[c]})
                }
            }
            "getBlock" if self.missing => json!({}),
            "getBlock" => {
                json!({"block":{"verboseData":{"hash":b,"selectedParentHash":a},"header":{"timestamp":1,"daaScore":1},"transactions":[]}})
            }
            _ => panic!("unexpected method {method}"),
        })
    }
}

fn assert_capture_rejected(missing: bool) {
    let a = "a".repeat(64);
    let mut store = Store::open_memory().unwrap();
    store.initialize(&a).unwrap();
    let snapshot = store.tracked_jobs().unwrap();
    let mut source = Source::new(Arc::new(Fixture {
        calls: AtomicUsize::new(0),
        missing,
    }));
    assert!(source.poll(&a).is_err());
    assert_eq!(store.cursor().unwrap().as_deref(), Some(a.as_str()));
    assert_eq!(store.tracked_jobs().unwrap(), snapshot);
}
#[test]
fn missing_block_retains_cursor_and_projection() {
    assert_capture_rejected(true);
}
#[test]
fn changed_branch_retains_cursor_and_projection() {
    assert_capture_rejected(false);
}

struct ChangingTip {
    calls: AtomicUsize,
    first: Vec<String>,
    fresh: Vec<String>,
    fresh_removed: Vec<String>,
}
impl Rpc for ChangingTip {
    fn call(&self, method: &str, request: &Value) -> Result<Value> {
        Ok(match method {
            "getInfo" => json!({"isSynced":true}),
            "getBlockDagInfo" => json!({"networkName":"kaspa-mainnet"}),
            "getVirtualChainFromBlock" => {
                if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    json!({"removedChainBlockHashes":[],"addedChainBlockHashes":self.first,
                        "acceptedTransactionIds":self.first.iter().map(|hash|
                            json!({"acceptingBlockHash":hash,"acceptedTransactionIds":[]})
                        ).collect::<Vec<_>>()})
                } else {
                    json!({"removedChainBlockHashes":self.fresh_removed,"addedChainBlockHashes":self.fresh})
                }
            }
            "getBlock" => {
                let id = request["hash"].as_str().unwrap();
                let position = self.first.iter().position(|hash| hash == id).unwrap();
                let parent = if position == 0 {
                    format!("{:064x}", 0)
                } else {
                    self.first[position - 1].clone()
                };
                json!({"block":{"verboseData":{"hash":id,"selectedParentHash":parent},
                    "header":{"timestamp":position + 1,"daaScore":position + 1},
                    "transactions":[]}})
            }
            _ => panic!("unexpected method {method}"),
        })
    }
}

fn changing_tip_with_removed(
    first: Vec<String>,
    fresh: Vec<String>,
    fresh_removed: Vec<String>,
) -> Result<oracle_job_indexer::chain::Batch> {
    let mut source = Source::new(Arc::new(ChangingTip {
        calls: AtomicUsize::new(0),
        first,
        fresh,
        fresh_removed,
    }));
    source.poll(&format!("{:064x}", 0))
}

fn changing_tip(
    first: Vec<String>,
    fresh: Vec<String>,
) -> Result<oracle_job_indexer::chain::Batch> {
    changing_tip_with_removed(first, fresh, vec![])
}

#[test]
fn tip_append_during_validation_keeps_captured_anchors() {
    let first: Vec<_> = (1..=2).map(|n| format!("{n:064x}")).collect();
    let mut fresh = first.clone();
    fresh.push(format!("{:064x}", 3));
    let batch = changing_tip(first.clone(), fresh).unwrap();
    assert_eq!(
        batch
            .anchors
            .iter()
            .map(|anchor| &anchor.hash)
            .collect::<Vec<_>>(),
        first.iter().collect::<Vec<_>>()
    );
    assert!(!batch.more);
}

#[test]
fn changed_committed_prefix_during_validation_defers_capture() {
    let first: Vec<_> = (1..=2).map(|n| format!("{n:064x}")).collect();
    let fresh = vec![first[0].clone(), format!("{:064x}", 9)];
    let error = changing_tip(first, fresh).unwrap_err();
    assert!(error.downcast_ref::<CaptureRace>().is_some());
}

#[test]
fn changed_reorganization_during_validation_is_a_retryable_race() {
    let first = vec![format!("{:064x}", 1)];
    let error =
        changing_tip_with_removed(first.clone(), first, vec![format!("{:064x}", 0)]).unwrap_err();
    assert!(matches!(
        error.downcast_ref::<CaptureRace>(),
        Some(CaptureRace::ReorganizationChanged)
    ));
}

#[test]
fn changed_suffix_beyond_bounded_batch_keeps_captured_prefix() {
    let first: Vec<_> = (1..=33).map(|n| format!("{n:064x}")).collect();
    let mut fresh = first.clone();
    fresh[32] = format!("{:064x}", 99);
    let batch = changing_tip(first.clone(), fresh).unwrap();
    assert_eq!(batch.anchors.len(), 32);
    assert_eq!(batch.anchors.last().unwrap().hash, first[31]);
    assert!(batch.more);
}

#[test]
fn ordered_updates_to_two_jobs_restore_original_on_rewind() {
    let mut store = Store::open_memory().unwrap();
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    let c = "c".repeat(64);
    let row = |id: &str, phase| JobUpdate::Upsert {
        id: id.into(),
        value: json!({"id":id,"phase":phase}),
    };
    store.initialize(&a).unwrap();
    store
        .apply_anchor(&b, &[row("one", 0), row("two", 0)])
        .unwrap();
    let original = store.tracked_jobs().unwrap();
    store
        .apply_anchor(
            &c,
            &[
                row("one", 1),
                row("two", 1),
                JobUpdate::Remove { id: "one".into() },
            ],
        )
        .unwrap();
    assert_eq!(
        store.tracked_jobs().unwrap(),
        vec![json!({"id":"two","phase":1})]
    );
    store.rewind(&[c], &b).unwrap();
    assert_eq!(store.tracked_jobs().unwrap(), original);
}

#[test]
fn anchor_bodies_fetch_concurrently_but_remain_in_accepted_order() {
    use std::{sync::atomic::AtomicUsize, time::Duration};
    struct Concurrent {
        active: AtomicUsize,
        peak: AtomicUsize,
    }
    impl Rpc for Concurrent {
        fn call(&self, method: &str, request: &Value) -> Result<Value> {
            let hashes: Vec<_> = (0..5).map(|n| format!("{n:064x}")).collect();
            Ok(match method {
                "getInfo" => json!({"isSynced":true}),
                "getBlockDagInfo" => json!({"networkName":"kaspa-mainnet"}),
                "getVirtualChainFromBlock" if request["includeAcceptedTransactionIds"] == true => {
                    json!({"removedChainBlockHashes":[],"addedChainBlockHashes":hashes[1..],"acceptedTransactionIds":hashes[1..].iter().map(|h| json!({"acceptingBlockHash":h,"acceptedTransactionIds":[]})).collect::<Vec<_>>()})
                }
                "getVirtualChainFromBlock" => {
                    json!({"removedChainBlockHashes":[],"addedChainBlockHashes":hashes[1..]})
                }
                "getBlock" => {
                    let n = hashes.iter().position(|h| *h == request["hash"]).unwrap();
                    let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
                    self.peak.fetch_max(active, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(20));
                    self.active.fetch_sub(1, Ordering::SeqCst);
                    json!({"block":{"verboseData":{"hash":hashes[n],"selectedParentHash":hashes[n-1]},"header":{"timestamp":n,"daaScore":n},"transactions":[]}})
                }
                _ => panic!("unexpected method {method}"),
            })
        }
    }
    let rpc = Arc::new(Concurrent {
        active: AtomicUsize::new(0),
        peak: AtomicUsize::new(0),
    });
    let mut source = Source::new(rpc.clone());
    let batch = source.poll(&format!("{:064x}", 0)).unwrap();
    assert_eq!(
        batch
            .anchors
            .iter()
            .map(|a| a.hash.clone())
            .collect::<Vec<_>>(),
        (1..5).map(|n| format!("{n:064x}")).collect::<Vec<_>>()
    );
    let peak = rpc.peak.load(Ordering::SeqCst);
    assert!((2..=4).contains(&peak), "peak concurrent calls was {peak}");
}
