//! Offline latency probe with slow historical audits and a fresh receipt.
use oracle_main::{
    reconcile_pool::{ReconcilePool, ReconcileRequest, ReconcileResult},
    runtime::wait_or_stop,
};
use oracle_node::chain::rpc::Rpc;
use serde_json::{Value, json};
use std::{
    sync::{Arc, atomic::AtomicBool},
    thread,
    time::{Duration, Instant},
};
struct Peer;
impl Rpc for Peer {
    fn call(&self, method: &str, p: &Value) -> anyhow::Result<Value> {
        thread::sleep(Duration::from_millis(5));
        Ok(match method {
            "getSelectedTipHash" => json!({"selectedTipHash":"bb".repeat(32)}),
            "getBlock" => json!({"block":{"header":{"daaScore":10}}}),
            "getVirtualChainFromBlock" if p["includeAcceptedTransactionIds"] == true => json!({
               "addedChainBlockHashes":["bb".repeat(32)],"removedChainBlockHashes":[],
               "acceptedTransactionIds":[{"acceptingBlockHash":"bb".repeat(32),"acceptedTransactionIds":["33".repeat(32)]}]
            }),
            "getVirtualChainFromBlock" => {
                if p["startHash"] == "cc".repeat(32) {
                    thread::sleep(Duration::from_millis(300));
                }
                json!({"addedChainBlockHashes":[],"removedChainBlockHashes":[]})
            }
            _ => panic!("unexpected RPC"),
        })
    }
}
#[test]
fn fresh_receipt_under_historical_load() {
    let mut pool = ReconcilePool::new(Arc::new(Peer), 4, 12).unwrap();
    for i in 0..9 {
        assert!(pool.submit(ReconcileRequest::Confirmed {
            txid: format!("{i:064x}"),
            block: "cc".repeat(32),
            generation: 0
        }));
    }
    let t = Instant::now();
    assert!(pool.submit(ReconcileRequest::Pending {
        txid: "33".repeat(32),
        anchor: "aa".repeat(32),
        cursor: "bb".repeat(32),
        generation: 0
    }));
    loop {
        wait_or_stop(&AtomicBool::new(false), Duration::from_millis(250));
        while let Some(r) = pool.try_recv() {
            if let ReconcileResult::Pending { acceptance, .. } = r {
                assert_eq!(
                    acceptance.unwrap().unwrap().accepting_block,
                    "bb".repeat(32)
                );
                eprintln!("receipt ready in {} ms", t.elapsed().as_millis());
                assert!(t.elapsed() < Duration::from_millis(240));
                return;
            }
        }
        assert!(t.elapsed() < Duration::from_secs(3));
    }
}
