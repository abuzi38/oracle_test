#[path = "support/attested_job.rs"]
mod attested_job;
use anyhow::{Result, bail};
use oracle_node::{
    chain::{Chain, Reorganization, rpc::Rpc},
    config::now,
    storage::Store,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
};
fn hash(n: u64) -> String {
    format!("{n:064x}")
}
struct Fixture {
    blocks: BTreeMap<String, Value>,
    chain: Value,
    utxos: Value,
    calls: Mutex<Vec<String>>,
}
impl Rpc for Fixture {
    fn call(&self, method: &str, p: &Value) -> Result<Value> {
        self.calls.lock().unwrap().push(method.into());
        Ok(match method {
            "getInfo" => json!({"isSynced":true,"isUtxoIndexed":true}),
            "getBlockDagInfo" => json!({"networkName":"kaspa-mainnet","pastMedianTime":now()*1000}),
            "getBlock" => {
                json!({"block":self.blocks.get(p["hash"].as_str().unwrap_or("")).cloned().unwrap_or(Value::Null)})
            }
            "getVirtualChainFromBlock" => self.chain.clone(),
            "getUtxosByAddresses" => self.utxos.clone(),
            _ => bail!("unexpected RPC {method}"),
        })
    }
}
fn block(id: &str, parent: &str, selected: bool) -> Value {
    json!({"verboseData":{"hash":id,"selectedParentHash":parent,"isChainBlock":selected},"header":{"timestamp":now()*1000,"blueScore":10},"transactions":[]})
}
fn fixture(chain: Value, blocks: BTreeMap<String, Value>) -> Arc<Fixture> {
    Arc::new(Fixture {
        blocks,
        chain,
        utxos: json!({"entries":[]}),
        calls: Mutex::new(vec![]),
    })
}
#[test]
fn empty_acceptance_groups_still_advance_complete_ordered_anchors() {
    let a = hash(1);
    let b = hash(2);
    let c = hash(3);
    let f = fixture(
        json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[b,c],"acceptedTransactionIds":[{"acceptingBlockHash":b,"acceptedTransactionIds":[]},{"acceptingBlockHash":c,"acceptedTransactionIds":[]}]}),
        BTreeMap::from([
            (b.clone(), block(&b, &a, true)),
            (c.clone(), block(&c, &b, true)),
        ]),
    );
    let mut chain = Chain::new(f, Path::new("/unused/compiler"));
    let scan = chain.scan_events(Some(&a)).unwrap();
    assert_eq!(scan.cursor, c);
    assert_eq!(scan.anchors, vec![b.clone(), c]);
    assert!(scan.events.is_empty());
    assert_eq!(scan.details[0]["previous_anchor"], a);
    assert_eq!(scan.details[1]["previous_anchor"], b);
}
#[test]
fn missing_acceptance_group_or_wrong_selected_parent_refuses_progress() {
    let a = hash(1);
    let b = hash(2);
    for (groups, parent) in [
        (json!([]), a.clone()),
        (
            json!([{"acceptingBlockHash":b,"acceptedTransactionIds":[]}]),
            hash(99),
        ),
    ] {
        let f = fixture(
            json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[b],"acceptedTransactionIds":groups}),
            BTreeMap::from([(b.clone(), block(&b, &parent, true))]),
        );
        let mut chain = Chain::new(f, Path::new("/unused/compiler"));
        assert!(chain.scan_events(Some(&a)).is_err());
    }
}
#[test]
fn reorganization_reports_proven_removed_suffix_and_common_ancestor() {
    let a = hash(1);
    let b = hash(2);
    let c = hash(3);
    let f = fixture(
        json!({"removedChainBlockHashes":[b],"addedChainBlockHashes":[c],"acceptedTransactionIds":[]}),
        BTreeMap::from([
            // The common ancestor may also have left the live tip after the
            // authoritative reorg snapshot; immutable path checks still prove it.
            (a.clone(), block(&a, &hash(0), false)),
            (b.clone(), block(&b, &a, false)),
            (c.clone(), block(&c, &a, false)),
        ]),
    );
    let mut chain = Chain::new(f, Path::new("/unused/compiler"));
    let error = chain.scan_events(Some(&b)).unwrap_err();
    let reorg = error.downcast_ref::<Reorganization>().unwrap();
    assert_eq!(reorg.ancestor, a);
    assert_eq!(reorg.removed, vec![b]);
    assert_eq!(reorg.added, vec![c]);
    chain.validate_reorg(reorg).unwrap();
}
#[test]
fn token_runtime_preserves_original_fixed_width_state_layout() {
    use sha2::{Digest, Sha256};
    let owner =
        hex::decode("1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f").unwrap();
    let program = oracle_node::chain::contracts::token_program(700_000_000_000, &owner, 0).unwrap();
    assert_eq!(program.len(), 4031);
    // Independently reconstructed from the original authenticated KCC1 profile.
    assert_eq!(
        hex::encode(Sha256::digest(&program)),
        "bb85ed1f1d692691e0f663265fac45668ed4bfd2765e12c8888955a5087654bf"
    );
}

#[test]
fn malformed_immutable_body_fields_never_authorize_snapshot_acceptance() {
    let a = hash(1);
    let b = hash(2);
    for fault in ["identity", "parent", "timestamp", "score"] {
        let mut body = block(&b, &a, true);
        match fault {
            "identity" => body["verboseData"]["hash"] = json!(hash(99)),
            "parent" => {
                body["verboseData"]
                    .as_object_mut()
                    .unwrap()
                    .remove("selectedParentHash");
            }
            "timestamp" => {
                body["header"].as_object_mut().unwrap().remove("timestamp");
            }
            _ => body["header"]["blueScore"] = json!("invalid"),
        }
        let rpc = fixture(
            json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[b],"acceptedTransactionIds":[{"acceptingBlockHash":b,"acceptedTransactionIds":[]}]}),
            BTreeMap::from([(b.clone(), body)]),
        );
        assert!(
            Chain::new(rpc, Path::new("/unused/compiler"))
                .scan_events(Some(&a))
                .is_err(),
            "fault {fault}"
        );
    }
}

#[test]
fn configurable_batch_limits_commit_only_complete_acceptance_groups() {
    let a = hash(1);
    let b = hash(2);
    let c = hash(3);
    let rpc = fixture(
        json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[b,c],"acceptedTransactionIds":[{"acceptingBlockHash":b,"acceptedTransactionIds":[]},{"acceptingBlockHash":c,"acceptedTransactionIds":[]}]}),
        BTreeMap::from([
            (b.clone(), block(&b, &a, true)),
            (c.clone(), block(&c, &b, true)),
        ]),
    );
    let limits = oracle_node::chain::ScanLimits {
        max_anchors_per_scan: 1,
        ..Default::default()
    };
    let scan = Chain::with_limits(rpc, Path::new("/unused/compiler"), limits)
        .unwrap()
        .scan_events(Some(&a))
        .unwrap();
    assert_eq!(scan.cursor, b);
    assert_eq!(scan.anchors.len(), 1);
    assert!(scan.more);
    let invalid = oracle_node::chain::ScanLimits {
        max_cache_bytes: 1,
        ..Default::default()
    };
    assert!(invalid.validate().is_err());
}

#[test]
fn cached_body_uses_authoritative_acceptance_snapshot_without_live_membership() {
    struct ChangingMembership {
        inner: Arc<Fixture>,
        selected: std::sync::atomic::AtomicBool,
    }
    impl Rpc for ChangingMembership {
        fn call(&self, method: &str, params: &Value) -> Result<Value> {
            let mut response = self.inner.call(method, params)?;
            if method == "getBlock" {
                response["block"]["verboseData"]["isChainBlock"] = self
                    .selected
                    .load(std::sync::atomic::Ordering::SeqCst)
                    .into();
            }
            Ok(response)
        }
    }
    let a = hash(1);
    let b = hash(2);
    let rpc = Arc::new(ChangingMembership {
        inner: fixture(
            json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[b],"acceptedTransactionIds":[{"acceptingBlockHash":b,"acceptedTransactionIds":[]}]}),
            BTreeMap::from([(b.clone(), block(&b, &a, true))]),
        ),
        selected: std::sync::atomic::AtomicBool::new(true),
    });
    let mut chain = Chain::new(rpc.clone(), Path::new("/unused/compiler"));
    assert_eq!(chain.scan_events(Some(&a)).unwrap().cursor, b);
    rpc.selected
        .store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(chain.scan_events(Some(&a)).unwrap().cursor, b);
    assert_eq!(
        rpc.inner
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m.as_str() == "getBlock")
            .count(),
        1,
        "immutable cached body needs no second membership RPC"
    );
    assert!(
        chain.header(&b, true).is_err(),
        "live authorization must still reject an anchor outside the selected chain"
    );
}

#[test]
fn accepted_ids_require_bodies_and_unaccepted_transactions_are_ignored() {
    let a = hash(1);
    let b = hash(2);
    let accepted = hash(10);
    let unrelated = hash(11);
    for missing in [false, true] {
        let mut body = block(&b, &a, true);
        body["transactions"] =
            json!([{"verboseData":{"transactionId":unrelated},"payload":"4f4a4f4202"}]);
        if !missing {
            body["transactions"]
                .as_array_mut()
                .unwrap()
                .push(json!({"verboseData":{"transactionId":accepted},"payload":"00"}));
        }
        let rpc = fixture(
            json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[b],"acceptedTransactionIds":[{"acceptingBlockHash":b,"acceptedTransactionIds":[accepted]}]}),
            BTreeMap::from([(b.clone(), body), (a.clone(), block(&a, &hash(0), true))]),
        );
        let result = Chain::new(rpc, Path::new("/unused/compiler")).scan_events(Some(&a));
        if missing {
            assert!(result.is_err());
        } else {
            let scan = result.unwrap();
            assert_eq!(scan.events.len(), 1);
            assert_eq!(scan.events[0]["txid"], accepted);
            assert_eq!(scan.cursor, b);
        }
    }
}

#[test]
fn reorg_proofs_and_confirmation_support_mass_bounded_transactions_above_old_count_caps() {
    let entry = json!({"amount":"1000","scriptPublicKey":{"version":0,"scriptPublicKey":"20".to_owned()+&"11".repeat(32)+"ac"},"covenantId":null,"isCoinbase":false});
    let snapshots = (0..40).map(|index| json!({"outpoint":{"transactionId":hash(100+index),"index":0},"utxoEntry":entry})).collect::<Vec<_>>();
    let inputs = (0..40)
        .map(|index| json!({"txid":hash(100+index),"index":0}))
        .collect::<Vec<_>>();
    let mut rpc = fixture(json!({}), BTreeMap::new());
    Arc::get_mut(&mut rpc).unwrap().utxos = json!({"entries":[snapshots[0]]});
    let chain = Chain::new(rpc, Path::new("/unused/compiler"));
    let prepared = json!({"input_utxos":snapshots,"inputs":inputs,"input_addresses":(0..40).map(|index|format!("kaspa:fixture{index}")).collect::<Vec<_>>()});
    assert!(chain.reorg_unconfirmed(&prepared).unwrap());
    let output = json!({"amount":"1000","scriptPublicKey":entry["scriptPublicKey"]});
    let mut rpc = fixture(json!({}), BTreeMap::new());
    Arc::get_mut(&mut rpc).unwrap().utxos =
        json!({"entries":[{"outpoint":{"transactionId":hash(77),"index":69},"utxoEntry":entry}]});
    let chain = Chain::new(rpc, Path::new("/unused/compiler"));
    assert!(
        chain
            .is_confirmed(&json!({"txid":hash(77),"transaction":{"outputs":vec![output;70]}}))
            .unwrap()
    );
}

#[test]
fn transient_validation_rpc_preserves_cursor_and_the_same_accepted_job_is_discovered_on_retry() {
    use oracle_node::chain::RetryableJobValidation;
    use std::sync::atomic::{AtomicBool, Ordering};
    struct FlakyUtxos {
        inner: Arc<Fixture>,
        fail: AtomicBool,
    }
    impl Rpc for FlakyUtxos {
        fn call(&self, method: &str, request: &Value) -> Result<Value> {
            if method == "getUtxosByAddresses" && self.fail.swap(false, Ordering::SeqCst) {
                bail!("synthetic temporary RPC outage");
            }
            self.inner.call(method, request)
        }
    }
    let compiler = std::env::var_os("ORACLE_NODE_COMPILER")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| concat!(env!("CARGO_MANIFEST_DIR"), "/bin/silverc").into());
    let time = now();
    let (_manifest, job_body, id, entries) = attested_job::job(time, 22, &compiler).unwrap();
    let a = hash(1);
    let b = hash(2);
    let mut body = block(&b, &a, true);
    body["transactions"] = json!([job_body]);
    let mut inner = fixture(
        json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[b],"acceptedTransactionIds":[{"acceptingBlockHash":b,"acceptedTransactionIds":[id]}]}),
        BTreeMap::from([(b.clone(), body)]),
    );
    Arc::get_mut(&mut inner).unwrap().utxos = json!({"entries":entries});
    let rpc = Arc::new(FlakyUtxos {
        inner,
        fail: AtomicBool::new(true),
    });
    let store = Store::open(Path::new(":memory:"), None).unwrap();
    store.set_cursor(&a).unwrap();
    let before = store.recovery_snapshot().unwrap();
    let mut chain = Chain::new(rpc, &compiler);
    let scan = chain.scan_events(Some(&a)).unwrap();
    let error = chain.validate_job(&scan.events[0]).unwrap_err();
    assert!(error.downcast_ref::<RetryableJobValidation>().is_some());
    assert_eq!(store.recovery_snapshot().unwrap(), before);
    let scan = chain
        .scan_events(store.get_cursor().unwrap().as_deref())
        .unwrap();
    let job = chain.validate_job(&scan.events[0]).unwrap();
    store.apply_scan(&json!({"cursor":scan.cursor,"scan_anchors":scan.anchors,"scan_anchor_details":scan.details,"jobs":[job],"now":time})).unwrap();
    assert_eq!(store.jobs().unwrap()[0]["job_id"], id);
    assert_eq!(store.get_cursor().unwrap().as_deref(), Some(b.as_str()));
}
