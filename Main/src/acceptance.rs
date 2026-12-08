//! Verify the Signer's exact acceptance proof against the current selected chain.
use crate::{
    recovery::{ChainAcceptance, accepting_block_orphaned},
    signer_ipc::AcceptedProof,
};
use anyhow::{Context, Result, ensure};
use oracle_node::chain::rpc::Rpc;
use serde_json::json;
use std::collections::BTreeSet;

/// Errors leave the durable intent unresolved and must never trigger resubmission.
pub fn verify_signer_acceptance(
    rpc: &dyn Rpc,
    expected_txid: &str,
    signer_proof: &AcceptedProof,
) -> Result<ChainAcceptance> {
    let hash = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    ensure!(
        hash(expected_txid) && signer_proof.txid == expected_txid,
        "Signer transaction ID differs from durable intent"
    );
    ensure!(
        hash(&signer_proof.accepting_block),
        "invalid accepting block hash"
    );
    ensure!(
        !accepting_block_orphaned(rpc, &signer_proof.accepting_block)?,
        "accepting block left selected chain"
    );
    let block = rpc.call(
        "getBlock",
        &json!({"hash":signer_proof.accepting_block,"includeTransactions":false}),
    )?;
    let parent = block["block"]["verboseData"]["selectedParentHash"]
        .as_str()
        .context("accepting block selected parent missing")?;
    ensure!(
        hash(parent) && parent != signer_proof.accepting_block,
        "invalid accepting block selected parent"
    );
    let chain = rpc.call(
        "getVirtualChainFromBlock",
        &json!({"startHash":parent,"includeAcceptedTransactionIds":true}),
    )?;
    ensure!(
        serde_json::to_vec(&chain)?.len() <= 8 * 1024 * 1024,
        "acceptance proof exceeds size bound"
    );
    let added = chain["addedChainBlockHashes"]
        .as_array()
        .context("added chain path missing")?;
    let removed = chain["removedChainBlockHashes"]
        .as_array()
        .context("removed chain path missing")?;
    let groups = chain["acceptedTransactionIds"]
        .as_array()
        .context("accepted transaction groups missing")?;
    ensure!(
        added.len() <= 8192 && removed.len() <= 8192 && groups.len() == added.len(),
        "invalid acceptance branch size"
    );
    let mut added_set = BTreeSet::new();
    for value in added {
        let block = value.as_str().context("added block missing")?;
        ensure!(
            hash(block) && added_set.insert(block),
            "invalid or duplicate added block"
        );
    }
    let mut removed_set = BTreeSet::new();
    for value in removed {
        let block = value.as_str().context("removed block missing")?;
        ensure!(
            hash(block) && removed_set.insert(block) && !added_set.contains(block),
            "invalid removed block"
        );
    }
    ensure!(
        added.first().and_then(|v| v.as_str()) == Some(signer_proof.accepting_block.as_str()),
        "accepting block is not on selected chain after its parent"
    );
    let mut seen_blocks = BTreeSet::new();
    let mut seen_txids = BTreeSet::new();
    let mut exact = false;
    for group in groups {
        let group_block = group["acceptingBlockHash"]
            .as_str()
            .context("acceptance group block missing")?;
        ensure!(
            added_set.contains(group_block) && seen_blocks.insert(group_block),
            "invalid acceptance group block"
        );
        let ids = group["acceptedTransactionIds"]
            .as_array()
            .context("accepted transaction IDs missing")?;
        for id in ids {
            let id = id.as_str().context("accepted transaction ID missing")?;
            ensure!(
                hash(id) && seen_txids.insert(id),
                "invalid or duplicate accepted transaction ID"
            );
            if group_block == signer_proof.accepting_block && id == expected_txid {
                exact = true;
            }
        }
    }
    ensure!(
        seen_blocks.len() == added.len() && exact,
        "transaction not accepted by claimed block"
    );
    let value = &block["block"]["header"]["daaScore"];
    let daa = value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
        .context("accepted block DAA missing")?;
    ensure!(daa > 0, "accepted block DAA missing");
    ensure!(
        !accepting_block_orphaned(rpc, &signer_proof.accepting_block)?,
        "accepting block left selected chain"
    );
    Ok(ChainAcceptance {
        accepting_block: signer_proof.accepting_block.clone(),
        acceptance_daa_score: daa,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct RpcFixture {
        orphan_at: usize,
        calls: AtomicUsize,
        timeout: bool,
    }
    impl Rpc for RpcFixture {
        fn call(&self, method: &str, request: &Value) -> Result<Value> {
            match method {
                "getVirtualChainFromBlock" if request["includeAcceptedTransactionIds"] == true => {
                    Ok(
                        json!({"removedChainBlockHashes":[],"addedChainBlockHashes":["bb".repeat(32)],"acceptedTransactionIds":[{"acceptingBlockHash":"bb".repeat(32),"acceptedTransactionIds":["aa".repeat(32)]}]}),
                    )
                }
                "getVirtualChainFromBlock" => {
                    if self.timeout {
                        anyhow::bail!("timeout");
                    }
                    let n = self.calls.fetch_add(1, Ordering::SeqCst);
                    Ok(
                        json!({"removedChainBlockHashes":if n >= self.orphan_at { vec!["bb".repeat(32)] } else { vec![] },"addedChainBlockHashes":[]}),
                    )
                }
                "getBlock" => Ok(
                    json!({"block":{"header":{"daaScore":"42"},"verboseData":{"selectedParentHash":"dd".repeat(32)}}}),
                ),
                _ => anyhow::bail!("unexpected RPC"),
            }
        }
    }
    fn proof() -> crate::signer_ipc::AcceptedProof {
        crate::signer_ipc::AcceptedProof {
            txid: "aa".repeat(32),
            accepting_block: "bb".repeat(32),
            fee_sompi: 1,
        }
    }
    #[test]
    fn verifies_exact_current_acceptance_and_daa() {
        let rpc = RpcFixture {
            orphan_at: usize::MAX,
            calls: AtomicUsize::new(0),
            timeout: false,
        };
        let result = verify_signer_acceptance(&rpc, &"aa".repeat(32), &proof()).unwrap();
        assert_eq!(result.accepting_block, "bb".repeat(32));
        assert_eq!(result.acceptance_daa_score, 42);
        assert!(verify_signer_acceptance(&rpc, &"cc".repeat(32), &proof()).is_err());
    }
    #[test]
    fn rejects_other_selected_block_for_same_txid() {
        struct WrongBlock;
        impl Rpc for WrongBlock {
            fn call(&self, method: &str, request: &Value) -> Result<Value> {
                match method {
                    "getBlock" => Ok(
                        json!({"block":{"header":{"daaScore":"42"},"verboseData":{"selectedParentHash":"dd".repeat(32)}}}),
                    ),
                    "getVirtualChainFromBlock"
                        if request["includeAcceptedTransactionIds"] == true =>
                    {
                        Ok(
                            json!({"removedChainBlockHashes":[],"addedChainBlockHashes":["bb".repeat(32)],"acceptedTransactionIds":[{"acceptingBlockHash":"bb".repeat(32),"acceptedTransactionIds":["ee".repeat(32)]}]}),
                        )
                    }
                    "getVirtualChainFromBlock" => {
                        Ok(json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[]}))
                    }
                    _ => anyhow::bail!("unexpected RPC"),
                }
            }
        }
        assert!(verify_signer_acceptance(&WrongBlock, &"aa".repeat(32), &proof()).is_err());
    }

    #[test]
    fn rejects_removed_block_and_rpc_failure() {
        for (orphan_at, timeout) in [(0, false), (1, false), (usize::MAX, true)] {
            let rpc = RpcFixture {
                orphan_at,
                calls: AtomicUsize::new(0),
                timeout,
            };
            assert!(verify_signer_acceptance(&rpc, &"aa".repeat(32), &proof()).is_err());
        }
    }
}
