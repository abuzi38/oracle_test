//! Bounded background selected-chain proof checks.
use crate::recovery::{self, ChainAcceptance, SelectedConflictPage};
use anyhow::{Result, ensure};
use oracle_node::chain::rpc::Rpc;
use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex, mpsc},
    time::Instant,
};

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
        scan_started: Instant,
        scan_finished: Instant,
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

const MAX_PRIORITY_BURST: usize = 3;

#[derive(Default)]
struct Queue {
    active: VecDeque<ReconcileRequest>,
    audits: VecDeque<ReconcileRequest>,
    burst: usize,
    closed: bool,
}

impl Queue {
    fn next(&mut self, active_only: bool) -> Option<ReconcileRequest> {
        if active_only {
            return self.active.pop_front();
        }
        // Shared workers alternate after a bounded burst. Each class stays FIFO.
        if !self.audits.is_empty() && (self.active.is_empty() || self.burst >= MAX_PRIORITY_BURST) {
            self.burst = 0;
            return self.audits.pop_front();
        }
        let request = self.active.pop_front()?;
        if !self.audits.is_empty() {
            self.burst += 1;
        }
        Some(request)
    }
}

#[derive(Default)]
struct Requests {
    queue: Mutex<Queue>,
    shared: Condvar,
    priority: Condvar,
}

impl Requests {
    fn recv(&self, active_only: bool) -> Option<ReconcileRequest> {
        let available = if active_only {
            &self.priority
        } else {
            &self.shared
        };
        let mut queue = self.queue.lock().ok()?;
        while !queue.closed {
            if let Some(request) = queue.next(active_only) {
                return Some(request);
            }
            queue = available.wait(queue).ok()?;
        }
        None
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Pending,
    Conflict,
    Audit,
}

/// The coordinator owns all journal writes. Results carry their original generation;
/// callers must discard stale results and verify the journal identity before applying them.
pub struct ReconcilePool {
    requests: Arc<Requests>,
    results: mpsc::Receiver<ReconcileResult>,
    capacity: usize,
    inflight: [usize; 3],
}

impl Drop for ReconcilePool {
    fn drop(&mut self) {
        self.requests
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed = true;
        self.requests.shared.notify_all();
        self.requests.priority.notify_all();
    }
}

impl ReconcilePool {
    /// Proof workers stay below the shared RPC limit so live job work retains a permit.
    pub fn new(rpc: Arc<dyn Rpc>, rpc_limit: usize, capacity: usize) -> Result<Self> {
        Self::with_audit_rpc(Arc::clone(&rpc), rpc, rpc_limit, capacity)
    }

    /// The caller shares one concurrency budget across both transports.
    /// Only historical confirmation checks use the audit connection.
    pub(crate) fn with_audit_rpc(
        rpc: Arc<dyn Rpc>,
        audit_rpc: Arc<dyn Rpc>,
        rpc_limit: usize,
        capacity: usize,
    ) -> Result<Self> {
        ensure!((2..=32).contains(&rpc_limit), "invalid shared RPC capacity");
        let workers = (rpc_limit - 1).min(16);
        ensure!(
            capacity >= workers && capacity <= 4096,
            "invalid reconciliation capacity"
        );
        let (result_sender, results) = mpsc::sync_channel(capacity);
        // Construct before spawning so a partial startup also closes the queue.
        let pool = Self {
            requests: Arc::new(Requests::default()),
            results,
            capacity,
            inflight: [0; 3],
        };
        for index in 0..workers {
            let receiver = Arc::clone(&pool.requests);
            let active_only = workers > 1 && index == 0;
            let result_sender = result_sender.clone();
            let dispatcher = crate::runtime::Dispatcher::current();
            let rpc = Arc::clone(&rpc);
            let audit_rpc = Arc::clone(&audit_rpc);
            std::thread::Builder::new()
                .name(format!("proof-{index}"))
                .spawn(move || {
                    while let Some(request) = receiver.recv(active_only) {
                        let result = match request {
                            ReconcileRequest::Pending {
                                txid,
                                anchor,
                                cursor,
                                generation,
                            } => {
                                let scan_started = Instant::now();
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
                                    scan_started,
                                    scan_finished: Instant::now(),
                                    acceptance,
                                }
                            }
                            ReconcileRequest::Confirmed {
                                txid,
                                block,
                                generation,
                            } => {
                                let orphaned =
                                    recovery::accepting_block_orphaned(audit_rpc.as_ref(), &block);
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
                        // Routine audits can immediately enqueue more audits.
                        let wake = matches!(
                            result,
                            ReconcileResult::Conflict { .. }
                                | ReconcileResult::Pending {
                                    acceptance: Ok(Some(_)),
                                    ..
                                }
                        );
                        if result_sender.send(result).is_err() {
                            return;
                        }
                        if wake {
                            dispatcher.notify();
                        }
                    }
                })?;
        }
        Ok(pool)
    }

    /// False leaves the candidate with the caller for a later scheduling pass.
    pub fn submit(&mut self, request: ReconcileRequest) -> bool {
        let kind = match request {
            ReconcileRequest::Pending { .. } => Kind::Pending,
            ReconcileRequest::Conflict { .. } => Kind::Conflict,
            ReconcileRequest::Confirmed { .. } => Kind::Audit,
        };
        // Include queued, executing and published results in the same bound.
        // Leave one slot per class, with remaining slots shared. A two-slot
        // pool reserves only Pending, and a single slot accepts any request.
        let mut counts = self.inflight;
        counts[kind as usize] += 1;
        let reserved = match self.capacity {
            1 => 0,
            2 => usize::from(counts[Kind::Pending as usize] == 0),
            _ => counts.iter().filter(|&&n| n == 0).count(),
        };
        if counts.iter().sum::<usize>() + reserved > self.capacity {
            return false;
        }
        let Ok(mut queue) = self.requests.queue.lock() else {
            return false;
        };
        if matches!(kind, Kind::Audit) {
            queue.audits.push_back(request);
        } else {
            queue.active.push_back(request);
        }
        self.inflight = counts;
        drop(queue);
        // An audit can only run on a shared worker.
        if !matches!(kind, Kind::Audit) {
            self.requests.priority.notify_one();
        }
        self.requests.shared.notify_one();
        true
    }

    pub fn try_recv(&mut self) -> Option<ReconcileResult> {
        let result = self.results.try_recv().ok()?;
        let kind = match result {
            ReconcileResult::Pending { .. } => Kind::Pending,
            ReconcileResult::Conflict { .. } => Kind::Conflict,
            ReconcileResult::Confirmed { .. } => Kind::Audit,
        };
        self.inflight[kind as usize] -= 1;
        Some(result)
    }

    pub fn inflight(&self) -> usize {
        self.inflight.iter().sum()
    }
}

#[cfg(test)]
#[path = "reconcile_pool_tests.rs"]
mod tests;
