//! Resource boundaries preserve whole acceptance groups and never advance SQL on error.
use anyhow::{Result, bail};
use oracle_node::{
    chain::{Chain, Reorganization, ScanLimits, rpc::Rpc},
    config::now,
    storage::Store,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
};
fn h(n: u64) -> String {
    format!("{n:064x}")
}
fn body(n: u64, parent: u64, txs: Vec<Value>) -> Value {
    json!({"verboseData":{"hash":h(n),"selectedParentHash":h(parent),"isChainBlock":false},"header":{"timestamp":now()*1000,"blueScore":n},"transactions":txs})
}
fn tx(n: u64) -> Value {
    json!({"verboseData":{"transactionId":h(n)},"payload":"00".repeat(64)})
}
fn delta(anchors: &[(u64, Vec<u64>)]) -> Value {
    json!({"removedChainBlockHashes":[],"addedChainBlockHashes":anchors.iter().map(|(n,_)|h(*n)).collect::<Vec<_>>(),"acceptedTransactionIds":anchors.iter().map(|(n,ids)|json!({"acceptingBlockHash":h(*n),"acceptedTransactionIds":ids.iter().map(|n|h(*n)).collect::<Vec<_>>()})).collect::<Vec<_>>()})
}
struct Data {
    response: Value,
    blocks: BTreeMap<String, Value>,
    reads: Vec<String>,
    calls: Vec<String>,
}
struct Fixture(Mutex<Data>);
impl Fixture {
    fn new(response: Value, blocks: Vec<(u64, Value)>) -> Arc<Self> {
        Arc::new(Self(Mutex::new(Data {
            response,
            blocks: blocks.into_iter().map(|(n, b)| (h(n), b)).collect(),
            reads: vec![],
            calls: vec![],
        })))
    }
}
impl Rpc for Fixture {
    fn call(&self, method: &str, p: &Value) -> Result<Value> {
        let mut d = self.0.lock().unwrap();
        d.calls.push(method.to_owned());
        Ok(match method {
            "getInfo" => json!({"isSynced":true,"isUtxoIndexed":true}),
            "getBlockDagInfo" => json!({"networkName":"kaspa-mainnet","pastMedianTime":now()*1000}),
            "getVirtualChainFromBlock" => d.response.clone(),
            "getBlock" => {
                let key = p["hash"].as_str().unwrap().to_owned();
                d.reads.push(key.clone());
                json!({"block":d.blocks.get(&key)})
            }
            _ => bail!("unexpected fixture operation"),
        })
    }
}
fn chain(rpc: Arc<Fixture>, limits: ScanLimits) -> Chain {
    Chain::with_limits(rpc, Path::new("/unused/compiler"), limits).unwrap()
}
fn fails_without_progress(c: &mut Chain) -> String {
    let store = Store::open(Path::new(":memory:"), None).unwrap();
    store.set_cursor(&h(1)).unwrap();
    let before = store.recovery_snapshot().unwrap();
    let error = c
        .scan_events(store.get_cursor().unwrap().as_deref())
        .unwrap_err()
        .to_string();
    assert_eq!(store.recovery_snapshot().unwrap(), before);
    error
}
#[test]
fn removed_proof_is_required_and_fresh_complete_response_recovers() {
    for value in [None, Some(Value::Null), Some(json!("invalid"))] {
        let mut response = delta(&[(2, vec![])]);
        if let Some(value) = value {
            response["removedChainBlockHashes"] = value;
        } else {
            response
                .as_object_mut()
                .unwrap()
                .remove("removedChainBlockHashes");
        }
        let rpc = Fixture::new(response, vec![(2, body(2, 1, vec![]))]);
        let mut c = chain(rpc.clone(), ScanLimits::default());
        fails_without_progress(&mut c);
        rpc.0.lock().unwrap().response = delta(&[(2, vec![])]);
        assert_eq!(c.scan_events(Some(&h(1))).unwrap().cursor, h(2));
    }
}
#[test]
fn response_byte_boundary_is_inclusive_and_can_recover_with_larger_budget() {
    let response = delta(&[(2, vec![])]);
    let size = serde_json::to_vec(&response).unwrap().len();
    let rpc = Fixture::new(response, vec![(2, body(2, 1, vec![]))]);
    let mut c = chain(
        rpc.clone(),
        ScanLimits {
            max_response_bytes: size - 1,
            ..Default::default()
        },
    );
    assert!(fails_without_progress(&mut c).contains("response exceeds capacity"));
    assert_eq!(
        chain(
            rpc,
            ScanLimits {
                max_response_bytes: size,
                ..Default::default()
            }
        )
        .scan_events(Some(&h(1)))
        .unwrap()
        .cursor,
        h(2)
    );
}
#[test]
fn block_byte_boundary_is_inclusive_and_failure_does_not_poison_cache() {
    let block = body(2, 1, vec![]);
    let size = serde_json::to_vec(&block).unwrap().len();
    let rpc = Fixture::new(delta(&[(2, vec![])]), vec![(2, block)]);
    let mut c = chain(
        rpc.clone(),
        ScanLimits {
            max_block_bytes: size - 1,
            ..Default::default()
        },
    );
    assert!(fails_without_progress(&mut c).contains("body exceeds capacity"));
    assert_eq!(
        chain(
            rpc,
            ScanLimits {
                max_block_bytes: size,
                ..Default::default()
            }
        )
        .scan_events(Some(&h(1)))
        .unwrap()
        .cursor,
        h(2)
    );
}
#[test]
fn one_acceptance_group_must_fit_in_full_and_event_envelope_is_counted() {
    let rpc = Fixture::new(delta(&[(2, vec![10])]), vec![(2, body(2, 1, vec![tx(10)]))]);
    let mut baseline = chain(rpc.clone(), ScanLimits::default());
    let event_size = serde_json::to_vec(&baseline.scan_events(Some(&h(1))).unwrap().events)
        .unwrap()
        .len();
    let raw_size = serde_json::to_vec(&tx(10)).unwrap().len();
    assert!(event_size > raw_size);
    for bound in [raw_size - 1, event_size - 1] {
        let mut c = chain(
            rpc.clone(),
            ScanLimits {
                max_scan_bytes: bound,
                ..Default::default()
            },
        );
        assert!(fails_without_progress(&mut c).contains("group exceeds capacity"));
    }
    let scan = chain(
        rpc,
        ScanLimits {
            max_scan_bytes: event_size,
            ..Default::default()
        },
    )
    .scan_events(Some(&h(1)))
    .unwrap();
    assert_eq!(scan.events.len(), 1);
    assert_eq!(scan.cursor, h(2));
}
#[test]
fn scan_byte_budget_splits_only_between_complete_groups_and_replays_remainder() {
    let rpc = Fixture::new(
        delta(&[(2, vec![10]), (3, vec![11])]),
        vec![(2, body(2, 1, vec![tx(10)])), (3, body(3, 2, vec![tx(11)]))],
    );
    let all = chain(rpc.clone(), ScanLimits::default())
        .scan_events(Some(&h(1)))
        .unwrap();
    let group_bytes = serde_json::to_vec(&vec![all.events[0].clone()])
        .unwrap()
        .len();
    let mut c = chain(
        rpc.clone(),
        ScanLimits {
            max_scan_bytes: group_bytes,
            ..Default::default()
        },
    );
    let first = c.scan_events(Some(&h(1))).unwrap();
    assert_eq!(first.cursor, h(2));
    assert_eq!(first.events.len(), 1);
    assert!(first.more);
    rpc.0.lock().unwrap().response = delta(&[(3, vec![11])]);
    let next = c.scan_events(Some(&first.cursor)).unwrap();
    assert_eq!(next.cursor, h(3));
    assert_eq!(next.events.len(), 1);
    assert_eq!(next.events[0]["txid"], h(11));
}
#[test]
fn mergeset_limit_rejects_excess_and_exact_boundary_recovers() {
    let mut anchor = body(2, 1, vec![]);
    anchor["verboseData"]["mergeSetBluesHashes"] = json!([h(4)]);
    let rpc = Fixture::new(
        delta(&[(2, vec![10])]),
        vec![
            (2, anchor),
            (1, body(1, 0, vec![])),
            (4, body(4, 1, vec![tx(10)])),
        ],
    );
    let mut c = chain(
        rpc.clone(),
        ScanLimits {
            max_merge_blocks: 1,
            ..Default::default()
        },
    );
    assert!(fails_without_progress(&mut c).contains("merge set exceeds capacity"));
    let scan = chain(
        rpc,
        ScanLimits {
            max_merge_blocks: 2,
            ..Default::default()
        },
    )
    .scan_events(Some(&h(1)))
    .unwrap();
    assert_eq!(scan.cursor, h(2));
    assert_eq!(scan.events.len(), 1);
}
#[test]
fn reorg_length_overlap_parent_and_cursor_proofs_fail_closed() {
    let cases = [
        (json!([h(1), h(2)]), json!([h(4)]), 1, "excessive"),
        (json!([h(1)]), json!([h(1)]), 128, "overlap"),
        (json!([h(1), h(2)]), json!([h(4)]), 128, "removed parent"),
        (json!([h(2)]), json!([h(4)]), 128, "excessive"),
    ];
    for (removed, added, bound, expected) in cases {
        let rpc = Fixture::new(
            json!({"removedChainBlockHashes":removed,"addedChainBlockHashes":added,"acceptedTransactionIds":[]}),
            vec![
                (1, body(1, 0, vec![])),
                (0, body(0, 0, vec![])),
                (4, body(4, 0, vec![])),
            ],
        );
        let mut c = chain(
            rpc.clone(),
            ScanLimits {
                max_reorg_anchors: bound,
                ..Default::default()
            },
        );
        assert!(fails_without_progress(&mut c).contains(expected));
        rpc.0.lock().unwrap().response = delta(&[(2, vec![])]);
        rpc.0
            .lock()
            .unwrap()
            .blocks
            .insert(h(2), body(2, 1, vec![]));
        assert_eq!(c.scan_events(Some(&h(1))).unwrap().cursor, h(2));
    }
    let rpc = Fixture::new(
        json!({"removedChainBlockHashes":[h(1)],"addedChainBlockHashes":[h(4)],"acceptedTransactionIds":[]}),
        vec![
            (1, body(1, 0, vec![])),
            (0, body(0, 0, vec![])),
            (4, body(4, 0, vec![])),
        ],
    );
    let error = chain(
        rpc,
        ScanLimits {
            max_reorg_anchors: 1,
            ..Default::default()
        },
    )
    .scan_events(Some(&h(1)))
    .unwrap_err();
    assert_eq!(
        error.downcast_ref::<Reorganization>().unwrap().ancestor,
        h(0)
    );
}
#[test]
fn cache_evicts_oldest_body_without_losing_acceptance_or_overflow() {
    let rpc = Fixture::new(
        delta(&[(2, vec![]), (3, vec![])]),
        vec![(2, body(2, 1, vec![])), (3, body(3, 2, vec![]))],
    );
    let size = serde_json::to_vec(&body(2, 1, vec![])).unwrap().len();
    let mut c = chain(
        rpc.clone(),
        ScanLimits {
            max_block_bytes: size,
            max_cache_bytes: size,
            ..Default::default()
        },
    );
    assert_eq!(c.scan_events(Some(&h(1))).unwrap().cursor, h(3));
    rpc.0.lock().unwrap().response = delta(&[(3, vec![])]);
    assert_eq!(c.scan_events(Some(&h(2))).unwrap().cursor, h(3));
    assert_eq!(rpc.0.lock().unwrap().reads, vec![h(2), h(3)]);
    rpc.0.lock().unwrap().response = delta(&[(2, vec![])]);
    assert_eq!(c.scan_events(Some(&h(1))).unwrap().cursor, h(2));
    assert_eq!(rpc.0.lock().unwrap().reads, vec![h(2), h(3), h(2)]);
}

#[test]
fn accepted_utxo_birth_uses_accepting_daa_not_containing_block_daa() {
    let mut anchor = body(2, 1, vec![]);
    anchor["header"]["daaScore"] = json!(608057962u64);
    let mut containing = body(1, 0, vec![tx(10)]);
    containing["header"]["daaScore"] = json!(608057960u64);
    let rpc = Fixture::new(delta(&[(2, vec![10])]), vec![(2, anchor), (1, containing)]);
    let scan = chain(rpc, ScanLimits::default())
        .scan_events(Some(&h(1)))
        .unwrap();
    assert_eq!(scan.events.len(), 1);
    assert_eq!(scan.events[0]["creation_daa_score"], 608057960u64);
    assert_eq!(scan.events[0]["acceptance_daa_score"], 608057962u64);
}

#[test]
fn unchanged_tip_uses_only_readiness_and_delta_rpc() {
    let rpc = Fixture::new(delta(&[]), vec![]);
    let scan = chain(rpc.clone(), ScanLimits::default())
        .scan_events(Some(&h(1)))
        .unwrap();
    assert_eq!(scan.cursor, h(1));
    assert!(scan.anchors.is_empty());
    assert!(!scan.more);
    assert_eq!(
        rpc.0.lock().unwrap().calls,
        ["getInfo", "getBlockDagInfo", "getVirtualChainFromBlock"]
    );
}

#[test]
fn valid_reorg_keeps_shared_merge_bodies_and_headers_never_prove_cached_membership() {
    let mut replacement = body(4, 2, vec![]);
    replacement["verboseData"]["mergeSetBluesHashes"] = json!([h(3)]);
    let rpc = Fixture::new(
        delta(&[(2, vec![]), (3, vec![30])]),
        vec![
            (2, body(2, 1, vec![])),
            (3, body(3, 2, vec![tx(30)])),
            (4, replacement),
        ],
    );
    let mut c = chain(rpc.clone(), ScanLimits::default());
    assert_eq!(c.scan_events(Some(&h(1))).unwrap().cursor, h(3));
    assert_eq!(rpc.0.lock().unwrap().reads, vec![h(2), h(3)]);
    assert_eq!(c.header(&h(3), false).unwrap()["selected"], Value::Null);
    assert_eq!(rpc.0.lock().unwrap().reads.len(), 2);
    // The cached body has false membership; a selected=true read must query
    // the current peer instead of accepting any cached membership value.
    rpc.0.lock().unwrap().blocks.get_mut(&h(3)).unwrap()["verboseData"]["isChainBlock"] =
        json!(true);
    assert_eq!(c.header(&h(3), true).unwrap()["selected"], true);
    rpc.0.lock().unwrap().blocks.get_mut(&h(3)).unwrap()["verboseData"]["isChainBlock"] =
        json!(false);
    assert!(
        c.header(&h(3), true)
            .unwrap_err()
            .is::<oracle_node::chain::ScanViewChanged>()
    );
    rpc.0.lock().unwrap().reads.clear();
    rpc.0.lock().unwrap().response = json!({
        "removedChainBlockHashes":[h(3)], "addedChainBlockHashes":[h(4)],
        "acceptedTransactionIds":[]
    });
    let error = c.scan_events(Some(&h(3))).unwrap_err();
    assert_eq!(
        error.downcast_ref::<Reorganization>().unwrap().ancestor,
        h(2)
    );
    // Removed header and ancestor use immutable bodies already in the cache.
    assert_eq!(rpc.0.lock().unwrap().reads, vec![h(4)]);
    rpc.0.lock().unwrap().response = delta(&[(4, vec![30])]);
    let scan = c.scan_events(Some(&h(2))).unwrap();
    assert_eq!(scan.cursor, h(4));
    assert_eq!(scan.events[0]["txid"], h(30));
    assert_eq!(scan.events[0]["accepting_block"], h(4));
    // Shared body3 survives the reorg; only replacement body4 is fetched.
    assert_eq!(rpc.0.lock().unwrap().reads, vec![h(4), h(4)]);
}

#[test]
fn malformed_scan_discards_previously_warm_bodies() {
    let rpc = Fixture::new(
        delta(&[(2, vec![])]),
        vec![(2, body(2, 1, vec![])), (3, body(3, 99, vec![]))],
    );
    let mut c = chain(rpc.clone(), ScanLimits::default());
    c.scan_events(Some(&h(1))).unwrap();
    rpc.0.lock().unwrap().response = delta(&[(3, vec![])]);
    assert!(
        c.scan_events(Some(&h(2)))
            .unwrap_err()
            .to_string()
            .contains("parent differs")
    );
    rpc.0.lock().unwrap().response = delta(&[(2, vec![])]);
    c.scan_events(Some(&h(1))).unwrap();
    assert_eq!(rpc.0.lock().unwrap().reads, vec![h(2), h(3), h(2)]);
}
