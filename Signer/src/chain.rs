//! One-shot submission and request-scoped accepted-DAG observation.
//! An RPC acknowledgment is not an acceptance proof. A failed observation does
//! not prove that the transaction was never submitted.

use oracle_node::chain::rpc::{Rpc, SubmissionRejected};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};

const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_ANCHORS: usize = 8192;
const POLL_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AcceptedProof {
    pub txid: String,
    pub accepting_block: String,
}

#[derive(Debug)]
pub enum ChainError {
    /// The RPC peer explicitly rejected this exact transaction.
    Rejected(String),
    /// Submission/acceptance is not established; never interpret as not sent.
    Technical(String),
}
impl fmt::Display for ChainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rejected(reason) => write!(f, "node rejected transaction: {reason}"),
            Self::Technical(reason) => write!(f, "transaction outcome not established: {reason}"),
        }
    }
}
impl std::error::Error for ChainError {}

pub struct Chain {
    rpc: Arc<dyn Rpc>,
}
struct Observation {
    accepted_block: Option<String>,
    last_added: Option<String>,
}
impl Chain {
    pub fn new(rpc: Arc<dyn Rpc>) -> Self {
        Self { rpc }
    }

    /// Submit once, then observe an exact txid on the selected accepted chain.
    /// The deadline bounds the observation loop; the initial tip read and
    /// one-shot submit run first, and each RPC has its own transport timeout.
    pub fn submit_and_observe(
        &self,
        transaction: &Value,
        txid: &str,
        deadline: Duration,
    ) -> Result<AcceptedProof, ChainError> {
        validate_hash(txid)?;
        let started = Instant::now();
        let anchor = self
            .rpc
            .call("getSelectedTipHash", &json!({}))
            .map_err(technical)?;
        let anchor = anchor["selectedTipHash"]
            .as_str()
            .ok_or_else(|| ChainError::Technical("selected tip missing".into()))?;
        validate_hash(anchor)?;
        let mut cursor = anchor.to_owned();

        // Exactly one submission call. Neither a transport error nor a later
        // deadline causes a new submit or a newly signed replacement.
        let ack = self.rpc.call(
            "submitTransaction",
            &json!({"transaction": transaction, "allowOrphan": false}),
        );
        let ack = match ack {
            Ok(value) => value,
            Err(error) => {
                if let Some(rejected) = error.downcast_ref::<SubmissionRejected>()
                    && rejected.txid == txid
                {
                    return Err(ChainError::Rejected(rejected.reason.clone()));
                }
                return Err(technical(error));
            }
        };
        if ack["transactionId"] != txid {
            return Err(ChainError::Technical(
                "node returned a different transaction ID".into(),
            ));
        }

        loop {
            if started.elapsed() >= deadline {
                return Err(ChainError::Technical(
                    "accepted-DAG observation deadline elapsed after submission".into(),
                ));
            }
            // Observe before reading so a change during the scan cannot be lost.
            let observed = self.rpc.chain_event_cursor();
            let first = self.accepted_block(&cursor, txid)?;
            if let Some(block) = first.accepted_block {
                // A fresh view must still contain the same acceptance. This
                // defeats a branch that was replaced during the first read.
                let second = self.accepted_block(&cursor, txid)?;
                if second.accepted_block.as_deref() == Some(block.as_str()) {
                    return Ok(AcceptedProof {
                        txid: txid.into(),
                        accepting_block: block,
                    });
                }
                if let Some(next) = second.last_added {
                    cursor = next;
                }
            } else if let Some(next) = first.last_added {
                // The pinned node returns bounded selected-chain batches.
                // Advance only after a fully inspected batch, or the target
                // may remain forever beyond the first batch.
                cursor = next;
            }
            let remaining = deadline.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(ChainError::Technical(
                    "accepted-DAG observation deadline elapsed after submission".into(),
                ));
            }
            let timeout = remaining.min(POLL_INTERVAL);
            if let Some(observed) = observed {
                self.rpc.wait_for_chain_change(observed, timeout);
            } else {
                std::thread::sleep(timeout);
            }
        }
    }

    fn accepted_block(&self, anchor: &str, txid: &str) -> Result<Observation, ChainError> {
        let value = self
            .rpc
            .call(
                "getVirtualChainFromBlock",
                &json!({"startHash": anchor, "includeAcceptedTransactionIds": true}),
            )
            .map_err(technical)?;
        if serde_json::to_vec(&value).map_err(technical)?.len() > MAX_RESPONSE_BYTES {
            return Err(ChainError::Technical(
                "acceptance proof exceeds byte budget".into(),
            ));
        }
        let added = hashes(&value["addedChainBlockHashes"])?;
        let removed = hashes(&value["removedChainBlockHashes"])?;
        if added.len() > MAX_ANCHORS || removed.len() > MAX_ANCHORS {
            return Err(ChainError::Technical(
                "acceptance chain exceeds anchor budget".into(),
            ));
        }
        let added_set: BTreeSet<_> = added.iter().cloned().collect();
        if added_set.len() != added.len() || removed.iter().any(|id| added_set.contains(id)) {
            return Err(ChainError::Technical("invalid acceptance branch".into()));
        }
        let groups = value["acceptedTransactionIds"]
            .as_array()
            .ok_or_else(|| ChainError::Technical("acceptance groups missing".into()))?;
        if groups.len() != added.len() {
            return Err(ChainError::Technical("incomplete acceptance groups".into()));
        }
        let mut seen = BTreeMap::new();
        let mut seen_txids = BTreeSet::new();
        for group in groups {
            let block = group["acceptingBlockHash"]
                .as_str()
                .ok_or_else(|| ChainError::Technical("accepting block missing".into()))?;
            validate_hash(block)?;
            if !added_set.contains(block) {
                return Err(ChainError::Technical(
                    "acceptance group is outside current branch".into(),
                ));
            }
            let ids = hashes(&group["acceptedTransactionIds"])?;
            if !ids.iter().all(|id| seen_txids.insert(id.clone())) {
                return Err(ChainError::Technical(
                    "transaction appears in multiple acceptance groups".into(),
                ));
            }
            if seen.insert(block.to_owned(), ids).is_some() {
                return Err(ChainError::Technical("duplicate acceptance group".into()));
            }
        }
        if seen.len() != added.len() {
            return Err(ChainError::Technical("incomplete acceptance groups".into()));
        }
        let accepted_block = added
            .iter()
            .find(|block| seen[*block].iter().any(|id| id == txid))
            .cloned();
        Ok(Observation {
            accepted_block,
            last_added: added.last().cloned(),
        })
    }
}

fn validate_hash(value: &str) -> Result<(), ChainError> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Err(ChainError::Technical("invalid 32-byte hash".into()))
    } else {
        Ok(())
    }
}
fn hashes(value: &Value) -> Result<Vec<String>, ChainError> {
    let rows = value
        .as_array()
        .ok_or_else(|| ChainError::Technical("hash list missing".into()))?;
    if rows.len() > MAX_ANCHORS {
        return Err(ChainError::Technical("hash list exceeds budget".into()));
    }
    rows.iter()
        .map(|row| {
            let hash = row
                .as_str()
                .ok_or_else(|| ChainError::Technical("hash value missing".into()))?;
            validate_hash(hash)?;
            Ok(hash.to_owned())
        })
        .collect()
}
fn technical(error: impl fmt::Display) -> ChainError {
    ChainError::Technical(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{Result, bail};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct RemovedAnchorRpc {
        scans: AtomicUsize,
        submits: AtomicUsize,
    }

    struct EventRpc {
        chain: RemovedAnchorRpc,
        waits: AtomicUsize,
        signal: bool,
    }

    impl EventRpc {
        fn new(signal: bool) -> Self {
            Self {
                chain: RemovedAnchorRpc {
                    scans: AtomicUsize::new(0),
                    submits: AtomicUsize::new(0),
                },
                waits: AtomicUsize::new(0),
                signal,
            }
        }
    }

    impl Rpc for EventRpc {
        fn call(&self, method: &str, request: &Value) -> Result<Value> {
            self.chain.call(method, request)
        }

        fn chain_event_cursor(&self) -> Option<u64> {
            // The first scan races a change to the selected chain.
            Some(self.chain.scans.load(Ordering::SeqCst) as u64)
        }

        fn wait_for_chain_change(&self, observed: u64, timeout: Duration) -> bool {
            assert_eq!(observed, 0, "capture the event generation before scanning");
            assert_eq!(self.chain.scans.load(Ordering::SeqCst), 1);
            assert!(timeout <= POLL_INTERVAL);
            self.waits.fetch_add(1, Ordering::SeqCst);
            if !self.signal {
                std::thread::sleep(timeout);
            }
            self.signal
        }
    }

    #[test]
    fn event_during_scan_and_timer_fallback_both_require_two_fresh_reads() {
        for signal in [true, false] {
            let rpc = Arc::new(EventRpc::new(signal));
            let proof = Chain::new(rpc.clone())
                .submit_and_observe(&json!({}), &"cc".repeat(32), Duration::from_secs(2))
                .unwrap();
            assert_eq!(proof.accepting_block, "bb".repeat(32));
            assert_eq!(rpc.waits.load(Ordering::SeqCst), 1);
            assert_eq!(rpc.chain.submits.load(Ordering::SeqCst), 1);
            assert_eq!(rpc.chain.scans.load(Ordering::SeqCst), 3);
        }
    }

    #[test]
    fn missing_event_never_extends_deadline_or_resubmits() {
        let rpc = Arc::new(EventRpc::new(false));
        let result = Chain::new(rpc.clone()).submit_and_observe(
            &json!({}),
            &"cc".repeat(32),
            Duration::from_millis(50),
        );
        assert!(matches!(result, Err(ChainError::Technical(_))));
        assert_eq!(rpc.waits.load(Ordering::SeqCst), 1);
        assert_eq!(rpc.chain.submits.load(Ordering::SeqCst), 1);
        assert_eq!(rpc.chain.scans.load(Ordering::SeqCst), 1);
    }

    impl Rpc for RemovedAnchorRpc {
        fn call(&self, method: &str, request: &Value) -> Result<Value> {
            let old = "aa".repeat(32);
            let replacement = "bb".repeat(32);
            let txid = "cc".repeat(32);
            match method {
                "getSelectedTipHash" => Ok(json!({"selectedTipHash": old})),
                "submitTransaction" => {
                    assert_eq!(request["allowOrphan"], false);
                    self.submits.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({"transactionId": txid}))
                }
                "getVirtualChainFromBlock" => {
                    assert_eq!(request["startHash"], old);
                    assert_eq!(request["includeAcceptedTransactionIds"], true);
                    let scan = self.scans.fetch_add(1, Ordering::SeqCst);
                    if scan == 0 {
                        Ok(
                            json!({"removedChainBlockHashes":[old],"addedChainBlockHashes":[],"acceptedTransactionIds":[]}),
                        )
                    } else {
                        Ok(
                            json!({"removedChainBlockHashes":[old],"addedChainBlockHashes":[replacement],"acceptedTransactionIds":[{"acceptingBlockHash":replacement,"acceptedTransactionIds":[txid]}]}),
                        )
                    }
                }
                _ => bail!("unexpected RPC method: {method}"),
            }
        }
    }

    #[test]
    fn removed_submit_anchor_with_empty_page_still_observes_replacement_once() {
        let rpc = Arc::new(RemovedAnchorRpc {
            scans: AtomicUsize::new(0),
            submits: AtomicUsize::new(0),
        });
        let result = Chain::new(rpc.clone())
            .submit_and_observe(&json!({}), &"cc".repeat(32), Duration::from_secs(2))
            .unwrap();
        assert_eq!(result.accepting_block, "bb".repeat(32));
        assert_eq!(result.txid, "cc".repeat(32));
        assert_eq!(rpc.submits.load(Ordering::SeqCst), 1);
        assert_eq!(rpc.scans.load(Ordering::SeqCst), 3);
    }
}
