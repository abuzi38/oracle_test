//! Bounded background selected-chain proof checks.
use crate::recovery::{self, ChainAcceptance, SelectedConflictPage};
use anyhow::{Result, ensure};
use oracle_node::chain::rpc::Rpc;
use std::sync::{Arc, Mutex, mpsc};

#[derive(Debug)]
pub enum ReconcileRequest {
    Pending {
        txid: String,
        anchor: String,
        cursor: String,
        generation: u64,
    },
    Conflict {
        txid: String,
        head: String,
        inputs: Vec<String>,
        cursor: String,
        generation: u64,
    },
    Confirmed {
        txid: String,
        block: String,
        generation: u64,
    },
}

#[derive(Debug)]
pub enum ReconcileResult {
    Pending {
        txid: String,
        anchor: String,
        cursor: String,
        generation: u64,
        acceptance: Result<Option<ChainAcceptance>>,
    },
    Conflict {
        txid: String,
        head: String,
        inputs: Vec<String>,
        cursor: String,
        generation: u64,
        scan: Result<SelectedConflictPage>,
    },
    Confirmed {
        txid: String,
        block: String,
        generation: u64,
        orphaned: Result<bool>,
    },
}

/// The coordinator owns all journal writes. Results carry their original generation;
/// callers must discard stale results and verify the journal identity before applying them.
pub struct ReconcilePool {
    requests: mpsc::SyncSender<ReconcileRequest>,
    results: mpsc::Receiver<ReconcileResult>,
    capacity: usize,
    inflight: usize,
}

impl ReconcilePool {
    /// Proof workers stay below the shared RPC limit so live job work retains a permit.
    pub fn new(rpc: Arc<dyn Rpc>, rpc_limit: usize, capacity: usize) -> Result<Self> {
        ensure!((2..=32).contains(&rpc_limit), "invalid shared RPC capacity");
        let workers = (rpc_limit - 1).min(16);
        ensure!(
            capacity >= workers && capacity <= 4096,
            "invalid reconciliation capacity"
        );
        let (sender, receiver) = mpsc::sync_channel::<ReconcileRequest>(capacity);
        let receiver = Arc::new(Mutex::new(receiver));
        let (result_sender, results) = mpsc::channel();
        for index in 0..workers {
            let receiver = Arc::clone(&receiver);
            let result_sender = result_sender.clone();
            let rpc = Arc::clone(&rpc);
            std::thread::Builder::new()
                .name(format!("proof-{index}"))
                .spawn(move || {
                    loop {
                        let request = match receiver.lock() {
                            Ok(queue) => queue.recv(),
                            Err(_) => return,
                        };
                        let Ok(request) = request else { return };
                        let result = match request {
                            ReconcileRequest::Pending {
                                txid,
                                anchor,
                                cursor,
                                generation,
                            } => {
                                let acceptance = recovery::find_accepted_through_cursor(
                                    rpc.as_ref(),
                                    &anchor,
                                    &txid,
                                    &cursor,
                                );
                                ReconcileResult::Pending {
                                    txid,
                                    anchor,
                                    cursor,
                                    generation,
                                    acceptance,
                                }
                            }
                            ReconcileRequest::Confirmed {
                                txid,
                                block,
                                generation,
                            } => {
                                let orphaned =
                                    recovery::accepting_block_orphaned(rpc.as_ref(), &block);
                                ReconcileResult::Confirmed {
                                    txid,
                                    block,
                                    generation,
                                    orphaned,
                                }
                            }
                            ReconcileRequest::Conflict {
                                txid,
                                head,
                                inputs,
                                cursor,
                                generation,
                            } => {
                                let scan = recovery::scan_selected_input_conflict(
                                    rpc.as_ref(),
                                    &cursor,
                                    &txid,
                                    &inputs,
                                );
                                ReconcileResult::Conflict {
                                    txid,
                                    head,
                                    inputs,
                                    cursor,
                                    generation,
                                    scan,
                                }
                            }
                        };
                        if result_sender.send(result).is_err() {
                            return;
                        }
                    }
                })?;
        }
        Ok(Self {
            requests: sender,
            results,
            capacity,
            inflight: 0,
        })
    }

    /// False leaves the candidate with the caller for a later scheduling pass.
    pub fn submit(&mut self, request: ReconcileRequest) -> bool {
        if self.inflight >= self.capacity {
            return false;
        }
        match self.requests.try_send(request) {
            Ok(()) => {
                self.inflight += 1;
                true
            }
            Err(_) => false,
        }
    }
    pub fn try_recv(&mut self) -> Option<ReconcileResult> {
        let result = self.results.try_recv().ok()?;
        self.inflight -= 1;
        Some(result)
    }
    pub fn inflight(&self) -> usize {
        self.inflight
    }
}

#[cfg(test)]
mod tests {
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
}
