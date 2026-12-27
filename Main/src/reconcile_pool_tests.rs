use super::*;
use crate::rpc_limit::LimitedRpc;
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::{Duration, Instant},
};
struct Fast {
    active: AtomicUsize,
    peak: AtomicUsize,
}
impl Rpc for Fast {
    fn call(&self, _: &str, _: &Value) -> Result<Value> {
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(active, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(1));
        self.active.fetch_sub(1, Ordering::SeqCst);
        Ok(json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[]}))
    }
}
#[test]
fn idle_wake_for_conflict_but_not_unresolved_or_audit() {
    let rpc = Arc::new(Fast {
        active: AtomicUsize::new(0),
        peak: AtomicUsize::new(0),
    });
    let mut pool = ReconcilePool::new(rpc, 2, 2).unwrap();
    let stop = AtomicBool::new(false);
    let txid = "11".repeat(32);
    let anchor = "22".repeat(32);
    assert!(pool.submit(ReconcileRequest::Confirmed {
        txid: txid.clone(),
        block: anchor.clone(),
        generation: 1,
    }));
    assert!(pool.submit(ReconcileRequest::Pending {
        // Force a lookup error independently of any optional tip reads.
        txid: "invalid".into(),
        anchor: anchor.clone(),
        cursor: anchor.clone(),
        generation: 1,
    }));
    let start = Instant::now();
    crate::runtime::wait_or_stop(&stop, Duration::from_millis(80));
    assert!(start.elapsed() >= Duration::from_millis(70));
    let results = [pool.try_recv().unwrap(), pool.try_recv().unwrap()];
    assert!(
        results
            .iter()
            .any(|r| matches!(r, ReconcileResult::Confirmed { .. }))
    );
    assert!(results.iter().any(|r| matches!(
        r,
        ReconcileResult::Pending {
            acceptance: Err(_),
            ..
        }
    )));
    let head = format!("{anchor}:0");
    assert!(pool.submit(ReconcileRequest::Conflict {
        txid,
        head: head.clone(),
        inputs: vec![head],
        cursor: anchor,
        generation: 1,
    }));
    let start = Instant::now();
    crate::runtime::wait_or_stop(&stop, Duration::from_millis(250));
    assert!(start.elapsed() < Duration::from_millis(200));
    assert!(matches!(
        pool.try_recv(),
        Some(ReconcileResult::Conflict { .. })
    ));
}

#[test]
fn conflict_request_returns_original_identity_and_generation() {
    let rpc = Arc::new(Fast {
        active: AtomicUsize::new(0),
        peak: AtomicUsize::new(0),
    });
    let mut pool = ReconcilePool::new(rpc, 2, 1).unwrap();
    let txid = "11".repeat(32);
    let head = format!("{}:0", "22".repeat(32));
    let cursor = "33".repeat(32);
    assert!(pool.submit(ReconcileRequest::Conflict {
        txid: txid.clone(),
        head: head.clone(),
        inputs: vec![head.clone()],
        cursor: cursor.clone(),
        generation: 7,
    }));
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(ReconcileResult::Conflict {
            txid: found_txid,
            head: found_head,
            inputs: found_inputs,
            cursor: found_cursor,
            generation,
            ..
        }) = pool.try_recv()
        {
            assert_eq!(found_inputs, vec![head.clone()]);
            assert_eq!(
                (found_txid, found_head, found_cursor, generation),
                (txid, head, cursor, 7)
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "conflict request did not complete"
        );
        std::thread::yield_now();
    }
}

#[test]
fn completes_300_checks_with_bounded_work_and_preserved_generation() {
    let rpc = Arc::new(Fast {
        active: AtomicUsize::new(0),
        peak: AtomicUsize::new(0),
    });
    let mut pool = ReconcilePool::new(rpc.clone(), 4, 12).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let (mut sent, mut received) = (0, 0);
    while received < 300 && Instant::now() < deadline {
        while sent < 300
            && pool.submit(ReconcileRequest::Confirmed {
                txid: format!("{sent:064x}"),
                block: "aa".repeat(32),
                generation: 7,
            })
        {
            sent += 1;
        }
        assert!(pool.inflight() <= 12);
        if let Some(result) = pool.try_recv() {
            match result {
                ReconcileResult::Confirmed {
                    generation,
                    orphaned,
                    ..
                } => {
                    assert_eq!(generation, 7);
                    assert!(!orphaned.unwrap());
                }
                _ => panic!("wrong result"),
            }
            received += 1;
        } else {
            std::thread::yield_now();
        }
    }
    assert_eq!(received, 300);
    assert!(rpc.peak.load(Ordering::SeqCst) <= 4);
}

struct HeldProof {
    active: AtomicUsize,
    release: AtomicBool,
}

impl Rpc for HeldProof {
    fn call(&self, method: &str, _: &Value) -> Result<Value> {
        match method {
            "getVirtualChainFromBlock" => {
                self.active.fetch_add(1, Ordering::SeqCst);
                while !self.release.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Ok(json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[]}))
            }
            "getSelectedTipHash" => Ok(json!({"selectedTipHash":"aa".repeat(32)})),
            _ => anyhow::bail!("unexpected RPC method: {method}"),
        }
    }
}

#[test]
fn unresolved_proofs_leave_rpc_capacity_for_new_jobs() {
    let held = Arc::new(HeldProof {
        active: AtomicUsize::new(0),
        release: AtomicBool::new(false),
    });
    let shared: Arc<dyn Rpc> = Arc::new(LimitedRpc::new(held.clone(), 4).unwrap());
    let mut pool = ReconcilePool::new(Arc::clone(&shared), 4, 16).unwrap();
    for i in 0..4 {
        assert!(pool.submit(ReconcileRequest::Confirmed {
            txid: format!("{i:064x}"),
            block: "bb".repeat(32),
            generation: 1,
        }));
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while held.active.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    // Three proof workers. Two may block in audits, the remaining worker
    // must still resolve a pending transaction without borrowing live capacity.
    assert!(pool.submit(ReconcileRequest::Pending {
        txid: "ee".repeat(32),
        anchor: "aa".repeat(32),
        cursor: "aa".repeat(32),
        generation: 1,
    }));
    while held.active.load(Ordering::SeqCst) < 3 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(held.active.load(Ordering::SeqCst) >= 3);
    // The fourth proof can enter only if the proof pool consumes every shared permit.
    let fourth_deadline = Instant::now() + Duration::from_millis(100);
    while held.active.load(Ordering::SeqCst) < 4 && Instant::now() < fourth_deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    let (sender, receiver) = mpsc::sync_channel(1);
    let coordinator = std::thread::spawn(move || {
        let _ = sender.send(shared.call("getSelectedTipHash", &json!({})));
    });
    let live_result = receiver.recv_timeout(Duration::from_millis(100));
    held.release.store(true, Ordering::SeqCst);
    coordinator.join().unwrap();
    assert!(live_result.is_ok(), "proof scans blocked the live RPC path");
}

fn pending(generation: u64) -> ReconcileRequest {
    ReconcileRequest::Pending {
        txid: "ee".repeat(32),
        anchor: "aa".repeat(32),
        cursor: "cc".repeat(32),
        generation,
    }
}

fn audit(generation: u64) -> ReconcileRequest {
    ReconcileRequest::Confirmed {
        txid: "11".repeat(32),
        block: "bb".repeat(32),
        generation,
    }
}

struct Accepted;
impl Rpc for Accepted {
    fn call(&self, method: &str, request: &Value) -> Result<Value> {
        let hash = "cc".repeat(32);
        match method {
            "getSelectedTipHash" => Ok(json!({"selectedTipHash":hash})),
            "getVirtualChainFromBlock" if request["includeAcceptedTransactionIds"] == true => {
                Ok(json!({
                    "removedChainBlockHashes":[],
                    "addedChainBlockHashes":[hash],
                    "acceptedTransactionIds":[{
                        "acceptingBlockHash":hash,
                        "acceptedTransactionIds":["ee".repeat(32)]
                    }]
                }))
            }
            "getVirtualChainFromBlock" => {
                Ok(json!({"removedChainBlockHashes":[], "addedChainBlockHashes":[]}))
            }
            "getBlock" => Ok(json!({"block":{"header":{"daaScore":"42"}}})),
            _ => anyhow::bail!("unexpected RPC"),
        }
    }
}

#[test]
fn pending_hit_wakes_after_result_publication_but_miss_stays_quiet() {
    let mut pool = ReconcilePool::new(Arc::new(Accepted), 2, 4).unwrap();
    let stop = AtomicBool::new(false);
    let mut miss = pending(10);
    if let ReconcileRequest::Pending { txid, .. } = &mut miss {
        *txid = "99".repeat(32);
    }
    assert!(pool.submit(miss));
    let start = Instant::now();
    crate::runtime::wait_or_stop(&stop, Duration::from_millis(80));
    assert!(start.elapsed() >= Duration::from_millis(70));
    assert!(matches!(
        pool.try_recv(),
        Some(ReconcileResult::Pending {
            acceptance: Ok(None),
            ..
        })
    ));
    assert!(pool.submit(pending(11)));
    let start = Instant::now();
    crate::runtime::wait_or_stop(&stop, Duration::from_millis(250));
    assert!(matches!(
        pool.try_recv(),
        Some(ReconcileResult::Pending {
            acceptance: Ok(Some(_)),
            generation: 11,
            ..
        })
    ));
    assert!(start.elapsed() < Duration::from_millis(200));
}

#[test]
fn reserved_capacity_includes_completed_results_until_drained() {
    let mut pool = ReconcilePool::new(Arc::new(Accepted), 2, 4).unwrap();
    assert!(pool.submit(audit(1)));
    assert!(pool.submit(audit(2)));
    assert!(!pool.submit(audit(3)));
    let head = format!("{}:0", "44".repeat(32));
    assert!(pool.submit(ReconcileRequest::Conflict {
        txid: "11".repeat(32),
        head: head.clone(),
        inputs: vec![head],
        cursor: "aa".repeat(32),
        generation: 4
    }));
    assert!(!pool.submit(audit(5)));
    assert!(pool.submit(pending(6)));
    assert_eq!(pool.inflight(), 4);
    assert!(!pool.submit(pending(7)));
    let deadline = Instant::now() + Duration::from_secs(2);
    while pool.inflight() != 0 {
        assert!(Instant::now() < deadline);
        if pool.try_recv().is_none() {
            std::thread::yield_now();
        }
    }
    assert!(pool.submit(pending(8)));
    assert!(pool.submit(pending(9)));
    assert!(!pool.submit(pending(10)));
    assert!(pool.submit(audit(11)));
}

#[test]
fn blocked_audits_cannot_occupy_every_proof_worker() {
    let held = Arc::new(HeldProof {
        active: AtomicUsize::new(0),
        release: AtomicBool::new(false),
    });
    let mut pool = ReconcilePool::new(held.clone(), 3, 8).unwrap();
    assert!(pool.submit(audit(0)));
    assert!(pool.submit(audit(1)));
    let deadline = Instant::now() + Duration::from_secs(2);
    while held.active.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    // A malformed probe finishes before any RPC. Neither audit can complete.
    let mut probe = pending(2);
    if let ReconcileRequest::Pending { txid, .. } = &mut probe {
        txid.clear();
    }
    assert!(pool.submit(probe));
    let result = pool.results.recv_timeout(Duration::from_millis(300));
    held.release.store(true, Ordering::SeqCst);
    assert!(matches!(
        result,
        Ok(ReconcileResult::Pending { generation: 2, .. })
    ));
}

#[test]
fn pending_overtakes_queued_audits_without_starvation() {
    let held = Arc::new(HeldProof {
        active: AtomicUsize::new(0),
        release: AtomicBool::new(false),
    });
    let mut pool = ReconcilePool::new(held.clone(), 2, 10).unwrap();
    assert!(pool.submit(audit(0)));
    let deadline = Instant::now() + Duration::from_secs(2);
    while held.active.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(pool.submit(audit(1)));
    assert!(pool.submit(audit(2)));
    for i in 3..9 {
        assert!(pool.submit(pending(i)));
    }
    held.release.store(true, Ordering::SeqCst);
    let mut order = vec![];
    while pool.inflight() != 0 {
        assert!(Instant::now() < deadline);
        match pool.try_recv() {
            Some(
                ReconcileResult::Pending { generation, .. }
                | ReconcileResult::Confirmed { generation, .. },
            ) => order.push(generation),
            Some(_) => panic!("unexpected conflict"),
            None => std::thread::yield_now(),
        }
    }
    assert_eq!(order, [0, 3, 4, 5, 1, 6, 7, 8, 2]);
}

/// Hold the historical response inside a synthetic serialized transport.
/// Only release the transport after the live requests have had a chance to finish.
struct SerializedSession {
    stream: Mutex<()>,
    entered: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl Rpc for SerializedSession {
    fn call(&self, method: &str, request: &Value) -> Result<Value> {
        let _stream = self.stream.lock().unwrap();
        if method == "getVirtualChainFromBlock" && request["startHash"] == "bb".repeat(32) {
            self.entered.send(())?;
            self.release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))?;
        } else if method == "getVirtualChainFromBlockV2" {
            return Ok(
                json!({"removedChainBlockHashes": [], "addedChainBlockHashes": [],
                "chainBlockAcceptedTransactions": []}),
            );
        }
        Accepted.call(method, request)
    }
}

fn session() -> (Arc<SerializedSession>, mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (entered, observed) = mpsc::channel();
    let (release, blocker) = mpsc::channel();
    (
        Arc::new(SerializedSession {
            stream: Mutex::new(()),
            entered,
            release: Mutex::new(blocker),
        }),
        observed,
        release,
    )
}

#[test]
fn separate_audit_stream_keeps_pending_and_conflict_live_until_audit_resumes() {
    let (live, live_entered, live_release) = session();
    let (historical, historical_entered, historical_release) = session();
    let mut pool = ReconcilePool::with_audit_rpc(live, historical, 3, 8).unwrap();
    assert!(pool.submit(audit(1)));
    // Wait for the audit to hold a stream, even if it is misrouted.
    let deadline = Instant::now() + Duration::from_secs(1);
    let used_audit = loop {
        if historical_entered.try_recv().is_ok() {
            break true;
        }
        if live_entered.try_recv().is_ok() {
            break false;
        }
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    };
    assert!(pool.submit(pending(2)));
    let head = format!("{}:0", "44".repeat(32));
    assert!(pool.submit(ReconcileRequest::Conflict {
        txid: "11".repeat(32),
        head: head.clone(),
        inputs: vec![head],
        cursor: "aa".repeat(32),
        generation: 3
    }));
    let mut received = Vec::new();
    let deadline = Instant::now() + Duration::from_millis(250);
    while received.len() < 2 && Instant::now() < deadline {
        if let Some(result) = pool.try_recv() {
            received.push(result);
        } else {
            std::thread::yield_now();
        }
    }
    let release = if used_audit {
        historical_release
    } else {
        live_release
    };
    release.send(()).unwrap();
    assert!(
        matches!(
            received.as_slice(),
            [
                ReconcileResult::Pending {
                    generation: 2,
                    acceptance: Ok(Some(_)),
                    ..
                },
                ReconcileResult::Conflict {
                    generation: 3,
                    scan: Ok(_),
                    ..
                }
            ]
        ),
        "live proofs were blocked by the audit: {received:?}"
    );
    assert!(used_audit);
    let deadline = Instant::now() + Duration::from_secs(1);
    while pool.inflight() > 0 {
        assert!(Instant::now() < deadline);
        if let Some(result) = pool.try_recv() {
            assert!(matches!(
                result,
                ReconcileResult::Confirmed {
                    generation: 1,
                    orphaned: Ok(false),
                    ..
                }
            ));
        }
        std::thread::yield_now();
    }
}
