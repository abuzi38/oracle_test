//! Read-only accepted-DAG proof for a durable transaction ID.
use anyhow::{Context, Result, ensure};
use oracle_node::chain::rpc::Rpc;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

const MAX_BRANCH: usize = 8192;
const MAX_BATCHES: usize = 4096;
const MAX_EMPTY_PAGES: usize = 2;
const MAX_SCAN_TIME: Duration = Duration::from_secs(300);
const MAX_CONFLICT_PAGE_BLOCKS: usize = 32;

#[derive(Debug)]
pub struct OwnTransactionAccepted;

impl std::fmt::Display for OwnTransactionAccepted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("own transaction is accepted; conflict proof unavailable")
    }
}

impl std::error::Error for OwnTransactionAccepted {}

/// A provisional selected-chain proof. Its marker must be revoked on reorg.
pub const CONFLICT_CONFIRMATIONS: u64 = 10;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChainAcceptance {
    pub accepting_block: String,
    pub acceptance_daa_score: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SelectedConflict {
    pub spender_txid: String,
    pub spent_outpoint: String,
    pub accepting_block: String,
    pub acceptance_blue_score: u64,
    pub checked_blue_score: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SelectedConflictPage {
    pub cursor: String,
    pub conflict: Option<SelectedConflict>,
}

/// Observe one bounded page of selected-chain spends of exact transaction inputs.
pub fn scan_selected_head_conflict(
    rpc: &dyn Rpc,
    cursor: &str,
    own_txid: &str,
    head_outpoint: &str,
) -> Result<SelectedConflictPage> {
    scan_selected_input_conflict(rpc, cursor, own_txid, &[head_outpoint.to_owned()])
}

/// A changed job head alone is not a conflict for a receipt, which never spends it.
pub fn scan_selected_input_conflict(
    rpc: &dyn Rpc,
    cursor: &str,
    own_txid: &str,
    input_outpoints: &[String],
) -> Result<SelectedConflictPage> {
    ensure!(
        hash32(cursor) && hash32(own_txid),
        "invalid conflict scan hash"
    );
    ensure!(
        !input_outpoints.is_empty() && input_outpoints.len() <= 69,
        "invalid conflict input count"
    );
    let mut inputs = BTreeMap::new();
    for outpoint in input_outpoints {
        let (id, index) = outpoint
            .split_once(':')
            .context("invalid conflict outpoint")?;
        ensure!(hash32(id), "invalid conflict outpoint transaction ID");
        let index: u32 = index.parse().context("invalid conflict outpoint index")?;
        ensure!(
            inputs
                .insert((id.to_ascii_lowercase(), index), outpoint.clone())
                .is_none(),
            "duplicate conflict input"
        );
    }
    let depth = CONFLICT_CONFIRMATIONS;
    let request = json!({"startHash":cursor,"minConfirmationCount":depth});
    let first = rpc.call("getVirtualChainFromBlockV2", &request)?;
    let first_page = parse_conflict_page(&first, cursor, own_txid, &inputs)?;
    let second = rpc.call("getVirtualChainFromBlockV2", &request)?;
    let second_page = parse_conflict_page(&second, cursor, own_txid, &inputs)?;
    ensure!(
        first_page.removed == second_page.removed
            && second_page.blocks.starts_with(&first_page.blocks)
            && second_page.groups.starts_with(&first_page.groups),
        "selected conflict branch changed during verification"
    );
    let Some((next, last_blue_score)) = first_page.blocks.last() else {
        return Ok(SelectedConflictPage {
            cursor: cursor.to_owned(),
            conflict: None,
        });
    };
    let selected_tip = selected_tip(rpc)?;
    let tip_block = rpc.call(
        "getBlock",
        &json!({"hash":selected_tip,"includeTransactions":false}),
    )?;
    let checked_blue_score = decimal(&tip_block["block"]["header"]["blueScore"])?;
    ensure!(
        checked_blue_score.saturating_sub(*last_blue_score) > depth,
        "selected conflict page is not beyond confirmation depth"
    );
    ensure!(
        !accepting_block_orphaned(rpc, next)?,
        "selected conflict page left selected chain"
    );
    Ok(SelectedConflictPage {
        cursor: next.clone(),
        conflict: first_page.conflict.map(|mut proof| {
            proof.checked_blue_score = checked_blue_score;
            proof
        }),
    })
}

struct ParsedConflictPage {
    removed: Vec<String>,
    blocks: Vec<(String, u64)>,
    groups: Vec<Value>,
    conflict: Option<SelectedConflict>,
}

fn parse_conflict_page(
    value: &Value,
    cursor: &str,
    own_txid: &str,
    input_outpoints: &BTreeMap<(String, u32), String>,
) -> Result<ParsedConflictPage> {
    ensure!(
        serde_json::to_vec(value)?.len() <= 32 * 1024 * 1024,
        "selected conflict response too large"
    );
    let removed = hashes(&value["removedChainBlockHashes"])?;
    let added = hashes(&value["addedChainBlockHashes"])?;
    let groups = value["chainBlockAcceptedTransactions"]
        .as_array()
        .context("selected acceptance groups missing")?;
    ensure!(
        removed.len() <= MAX_BRANCH && added.len() <= MAX_BRANCH && groups.len() == added.len(),
        "invalid selected conflict page length"
    );
    ensure!(
        removed.first().is_none_or(|first| first == cursor),
        "removed conflict path does not start at cursor"
    );
    let removed_set: BTreeSet<_> = removed.iter().collect();
    let added_set: BTreeSet<_> = added.iter().collect();
    ensure!(
        removed_set.len() == removed.len()
            && added_set.len() == added.len()
            && removed_set.is_disjoint(&added_set)
            && !added_set.contains(&cursor.to_owned()),
        "invalid selected conflict branch"
    );
    let mut blocks = Vec::new();
    let mut accepted_ids = BTreeSet::new();
    let mut matched_spends = BTreeMap::new();
    let mut conflict = None;
    for (hash, group) in added.iter().zip(groups).take(MAX_CONFLICT_PAGE_BLOCKS) {
        ensure!(
            group["chainBlockHeader"]["hash"] == *hash,
            "selected acceptance group hash differs from chain"
        );
        let blue_score = decimal(&group["chainBlockHeader"]["blueScore"])?;
        ensure!(
            blocks.last().is_none_or(|(_, prior)| blue_score > *prior),
            "selected chain blue scores do not advance"
        );
        blocks.push((hash.clone(), blue_score));
        for tx in group["acceptedTransactions"]
            .as_array()
            .context("selected accepted transactions missing")?
        {
            let txid = tx["verboseData"]["transactionId"]
                .as_str()
                .context("selected accepted transaction ID missing")?;
            ensure!(
                hash32(txid) && accepted_ids.insert(txid.to_owned()),
                "invalid or duplicate selected transaction ID"
            );
            if txid.eq_ignore_ascii_case(own_txid) {
                return Err(OwnTransactionAccepted.into());
            }
            for input in tx["inputs"]
                .as_array()
                .context("selected transaction inputs missing")?
            {
                let outpoint = &input["previousOutpoint"];
                let input_id = outpoint["transactionId"]
                    .as_str()
                    .context("selected input outpoint transaction ID missing")?;
                let input_index = decimal(&outpoint["index"])?;
                ensure!(
                    hash32(input_id) && input_index <= u32::MAX as u64,
                    "invalid selected input outpoint"
                );
                let key = (input_id.to_ascii_lowercase(), input_index as u32);
                if let Some(target) = input_outpoints.get(&key) {
                    ensure!(
                        matched_spends.insert(key, txid).is_none(),
                        "multiple selected spenders of one input"
                    );
                    if conflict.is_none() {
                        conflict = Some(SelectedConflict {
                            spender_txid: txid.to_owned(),
                            spent_outpoint: target.clone(),
                            accepting_block: hash.clone(),
                            acceptance_blue_score: blue_score,
                            checked_blue_score: 0,
                        });
                    }
                }
            }
        }
    }
    Ok(ParsedConflictPage {
        removed,
        blocks,
        groups: groups[..added.len().min(MAX_CONFLICT_PAGE_BLOCKS)].to_vec(),
        conflict,
    })
}

/// A missing match is unresolved, never proof that submission did not happen.
pub fn find_accepted(rpc: &dyn Rpc, anchor: &str, txid: &str) -> Result<Option<ChainAcceptance>> {
    ensure!(
        hash32(anchor) && hash32(txid),
        "invalid acceptance lookup hash"
    );
    let first = scan(rpc, anchor, txid)?;
    let Some(block) = first else { return Ok(None) };
    ensure!(
        scan(rpc, anchor, txid)?.as_deref() == Some(&block),
        "acceptance branch changed during verification"
    );
    let details = rpc.call(
        "getBlock",
        &json!({"hash":block,"includeTransactions":false}),
    )?;
    let daa = decimal(&details["block"]["header"]["daaScore"])?;
    ensure!(daa > 0, "accepted block DAA missing");
    Ok(Some(ChainAcceptance {
        accepting_block: block,
        acceptance_daa_score: daa,
    }))
}

/// Prove acceptance no later than a durable Main cursor on the same selected chain.
pub fn find_accepted_through_cursor(
    rpc: &dyn Rpc,
    anchor: &str,
    txid: &str,
    cursor: &str,
) -> Result<Option<ChainAcceptance>> {
    ensure!(
        hash32(anchor) && hash32(txid) && hash32(cursor),
        "invalid acceptance lookup hash"
    );
    let first = scan_with_budget(rpc, anchor, txid, MAX_SCAN_TIME, Some(cursor))?;
    let Some(block) = first else { return Ok(None) };
    ensure!(
        scan_with_budget(rpc, anchor, txid, MAX_SCAN_TIME, Some(cursor))?.as_deref()
            == Some(&block),
        "acceptance branch changed during verification"
    );
    let details = rpc.call(
        "getBlock",
        &json!({"hash":block,"includeTransactions":false}),
    )?;
    let daa = decimal(&details["block"]["header"]["daaScore"])?;
    ensure!(daa > 0, "accepted block DAA missing");
    Ok(Some(ChainAcceptance {
        accepting_block: block,
        acceptance_daa_score: daa,
    }))
}

/// A confirmed block can be rolled back only when the node explicitly removes that block.
/// The first removed hash is the proof; later removal ancestry is irrelevant to this decision.
pub fn accepting_block_orphaned(rpc: &dyn Rpc, block: &str) -> Result<bool> {
    ensure!(hash32(block), "invalid accepting block hash");
    let response = rpc.call(
        "getVirtualChainFromBlock",
        &json!({"startHash":block,"includeAcceptedTransactionIds":false}),
    )?;
    ensure!(
        serde_json::to_vec(&response)?.len() <= 8 * 1024 * 1024,
        "orphan proof response too large"
    );
    let removed = hashes(&response["removedChainBlockHashes"])?;
    let added = hashes(&response["addedChainBlockHashes"])?;
    ensure!(
        removed.len() <= MAX_BRANCH && added.len() <= MAX_BRANCH,
        "orphan proof branch too long"
    );
    let removed_set: BTreeSet<_> = removed.iter().collect();
    let added_set: BTreeSet<_> = added.iter().collect();
    ensure!(
        removed_set.len() == removed.len(),
        "duplicate removed block"
    );
    ensure!(added_set.len() == added.len(), "duplicate added block");
    ensure!(
        removed_set.is_disjoint(&added_set),
        "orphan proof paths overlap"
    );
    if removed.is_empty() {
        return Ok(false);
    }
    ensure!(
        removed[0] == block,
        "removed path does not start at accepting block"
    );
    Ok(true)
}

fn scan(rpc: &dyn Rpc, anchor: &str, txid: &str) -> Result<Option<String>> {
    scan_with_budget(rpc, anchor, txid, MAX_SCAN_TIME, None)
}

fn scan_with_budget(
    rpc: &dyn Rpc,
    anchor: &str,
    txid: &str,
    budget: Duration,
    required_cursor: Option<&str>,
) -> Result<Option<String>> {
    let started = Instant::now();
    ensure!(started.elapsed() < budget, "accepted chain scan timed out");
    // A durable cursor already fixes the boundary. Empty pages still need
    // a fresh tip below to distinguish a stalled scan from a reached tip.
    let mut tip = match required_cursor {
        Some(cursor) => cursor.to_owned(),
        None => selected_tip(rpc)?,
    };
    ensure!(started.elapsed() < budget, "accepted chain scan timed out");
    let mut cursor = anchor.to_owned();
    let mut found = None;
    let mut empty_pages = 0;
    for _ in 0..MAX_BATCHES {
        ensure!(started.elapsed() < budget, "accepted chain scan timed out");
        let boundary = required_cursor.unwrap_or(&tip);
        if cursor == boundary {
            if let Some(required_cursor) = required_cursor {
                ensure!(
                    !accepting_block_orphaned(rpc, required_cursor)?,
                    "acceptance cursor was removed"
                );
                ensure!(started.elapsed() < budget, "accepted chain scan timed out");
            }
            return Ok(found);
        }
        let value = rpc.call(
            "getVirtualChainFromBlock",
            &json!({
                "startHash":cursor,"includeAcceptedTransactionIds":true
            }),
        )?;
        ensure!(started.elapsed() < budget, "accepted chain scan timed out");
        let (next, accepted, removed, reached_boundary) = scan_batch(&value, txid, boundary)?;
        ensure!(started.elapsed() < budget, "accepted chain scan timed out");
        if let Some(required_cursor) = required_cursor {
            let added = hashes(&value["addedChainBlockHashes"])?;
            let added_set: BTreeSet<_> = added.iter().collect();
            let removed_set: BTreeSet<_> = removed.iter().collect();
            ensure!(
                removed_set.len() == removed.len(),
                "duplicate removed block"
            );
            ensure!(
                removed_set.is_disjoint(&added_set),
                "acceptance paths overlap"
            );
            ensure!(
                !removed.iter().any(|hash| hash == required_cursor),
                "acceptance cursor was removed"
            );
        }
        if removed.iter().any(|block| found.as_ref() == Some(block)) {
            found = None;
        }
        if let Some(accepted) = accepted {
            found = Some(accepted);
        }
        if reached_boundary {
            if let Some(required_cursor) = required_cursor {
                ensure!(
                    !accepting_block_orphaned(rpc, required_cursor)?,
                    "acceptance cursor was removed"
                );
                ensure!(started.elapsed() < budget, "accepted chain scan timed out");
            }
            return Ok(found);
        }
        let Some(next) = next else {
            tip = selected_tip(rpc)?;
            ensure!(started.elapsed() < budget, "accepted chain scan timed out");
            if removed.is_empty() && cursor == tip {
                ensure!(
                    required_cursor.is_none(),
                    "accepted chain scan did not reach acceptance cursor"
                );
                return Ok(found);
            }
            empty_pages += 1;
            ensure!(
                empty_pages < MAX_EMPTY_PAGES,
                "accepted chain scan did not reach selected tip"
            );
            if !removed.is_empty() {
                cursor = anchor.to_owned();
                found = None;
            }
            continue;
        };
        ensure!(next != cursor, "accepted chain scan did not advance");
        empty_pages = 0;
        cursor = next;
    }
    anyhow::bail!("accepted chain scan exceeded batch budget")
}

fn selected_tip(rpc: &dyn Rpc) -> Result<String> {
    let response = rpc.call("getSelectedTipHash", &json!({}))?;
    let tip = response["selectedTipHash"]
        .as_str()
        .context("selected tip missing")?;
    ensure!(hash32(tip), "invalid selected tip");
    Ok(tip.to_owned())
}

fn scan_batch(
    value: &Value,
    txid: &str,
    tip: &str,
) -> Result<(Option<String>, Option<String>, Vec<String>, bool)> {
    ensure!(
        serde_json::to_vec(&value)?.len() <= 8 * 1024 * 1024,
        "acceptance response too large"
    );
    let added = hashes(&value["addedChainBlockHashes"])?;
    let removed = hashes(&value["removedChainBlockHashes"])?;
    ensure!(
        added.len() <= MAX_BRANCH && removed.len() <= MAX_BRANCH,
        "acceptance branch too long"
    );
    let groups = value["acceptedTransactionIds"]
        .as_array()
        .context("accepted transaction groups missing")?;
    ensure!(
        groups.len() == added.len(),
        "accepted transaction groups incomplete"
    );
    let added_set: BTreeSet<_> = added.iter().cloned().collect();
    ensure!(
        added_set.len() == added.len(),
        "duplicate selected branch hash"
    );
    let mut mapped = BTreeMap::new();
    let mut all_ids = BTreeSet::new();
    for group in groups {
        let block = group["acceptingBlockHash"]
            .as_str()
            .context("accepting block missing")?;
        ensure!(
            added_set.contains(block),
            "accepted group outside selected branch"
        );
        let ids = hashes(&group["acceptedTransactionIds"])?;
        ensure!(
            ids.iter().all(|id| all_ids.insert(id.clone())),
            "duplicate accepted transaction"
        );
        ensure!(
            mapped.insert(block.to_owned(), ids).is_none(),
            "duplicate accepted group"
        );
    }
    ensure!(mapped.len() == added.len(), "accepted groups incomplete");
    let reached_tip_at = added.iter().position(|hash| hash == tip);
    let visible = reached_tip_at.map_or(added.len(), |index| index + 1);
    let accepted = added[..visible]
        .iter()
        .find(|block| mapped[*block].iter().any(|id| id == txid))
        .cloned();
    let reached_tip = reached_tip_at.is_some();
    Ok((added.last().cloned(), accepted, removed, reached_tip))
}

fn hashes(value: &Value) -> Result<Vec<String>> {
    value
        .as_array()
        .context("hash list missing")?
        .iter()
        .map(|value| {
            let hash = value.as_str().context("hash item missing")?;
            ensure!(hash32(hash), "invalid branch hash");
            Ok(hash.to_owned())
        })
        .collect()
}

fn decimal(value: &Value) -> Result<u64> {
    value
        .as_str()
        .and_then(|v| v.parse().ok())
        .or_else(|| value.as_u64())
        .context("DAA score missing or invalid")
}

fn hash32(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CursorProofRpc {
        page: Value,
        orphaned: bool,
    }

    impl Rpc for CursorProofRpc {
        fn call(&self, method: &str, request: &Value) -> Result<Value> {
            let anchor = "aa".repeat(32);
            let cursor = "cc".repeat(32);
            match method {
                "getSelectedTipHash" => Ok(json!({"selectedTipHash":"dd".repeat(32)})),
                "getVirtualChainFromBlock"
                    if request["startHash"] == anchor
                        && request["includeAcceptedTransactionIds"] == true =>
                {
                    Ok(self.page.clone())
                }
                "getVirtualChainFromBlock"
                    if request["startHash"] == cursor
                        && request["includeAcceptedTransactionIds"] == false =>
                {
                    Ok(json!({
                        "removedChainBlockHashes":if self.orphaned {vec![cursor]} else {vec![]},
                        "addedChainBlockHashes":[]
                    }))
                }
                "getBlock"
                    if request["hash"] == "bb".repeat(32) || request["hash"] == "cc".repeat(32) =>
                {
                    Ok(json!({"block":{"header":{"daaScore":"42"}}}))
                }
                _ => anyhow::bail!("unexpected RPC method"),
            }
        }
    }

    fn cursor_page(added: Vec<String>) -> Value {
        json!({
            "acceptedTransactionIds":added.iter().map(|hash| json!({
                "acceptingBlockHash":hash,
                "acceptedTransactionIds":if hash == &"bb".repeat(32) {
                    vec!["ee".repeat(32)]
                } else {vec![]}
            })).collect::<Vec<_>>(),
            "addedChainBlockHashes":added,
            "removedChainBlockHashes":[]
        })
    }

    #[test]
    fn cursor_proof_accepts_only_at_or_before_durable_cursor() {
        let anchor = "aa".repeat(32);
        let accepting = "bb".repeat(32);
        let cursor = "cc".repeat(32);
        let tip = "dd".repeat(32);
        let before = CursorProofRpc {
            page: cursor_page(vec![accepting.clone(), cursor.clone(), tip.clone()]),
            orphaned: false,
        };
        let proof = find_accepted_through_cursor(&before, &anchor, &"ee".repeat(32), &cursor)
            .unwrap()
            .unwrap();
        assert_eq!(proof.accepting_block, accepting);
        assert_eq!(proof.acceptance_daa_score, 42);

        let after = CursorProofRpc {
            page: cursor_page(vec![cursor.clone(), accepting, tip]),
            orphaned: false,
        };
        assert!(
            find_accepted_through_cursor(&after, &anchor, &"ee".repeat(32), &cursor)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn cursor_proof_accepts_transaction_at_durable_cursor() {
        let anchor = "aa".repeat(32);
        let cursor = "cc".repeat(32);
        let page = json!({
            "addedChainBlockHashes":[cursor.clone(),"dd".repeat(32)],
            "removedChainBlockHashes":[],
            "acceptedTransactionIds":[
                {"acceptingBlockHash":cursor.clone(),"acceptedTransactionIds":["ee".repeat(32)]},
                {"acceptingBlockHash":"dd".repeat(32),"acceptedTransactionIds":[]}
            ]
        });
        let rpc = CursorProofRpc {
            page,
            orphaned: false,
        };
        let proof = find_accepted_through_cursor(&rpc, &anchor, &"ee".repeat(32), &cursor)
            .unwrap()
            .unwrap();
        assert_eq!(proof.accepting_block, cursor);
    }

    struct CursorPastSampledTip {
        tip_reads: AtomicUsize,
        scans: AtomicUsize,
        orphan_checks: AtomicUsize,
    }

    impl Rpc for CursorPastSampledTip {
        fn call(&self, method: &str, request: &Value) -> Result<Value> {
            let anchor = "aa".repeat(32);
            let accepting = "bb".repeat(32);
            let cursor = "cc".repeat(32);
            match method {
                "getSelectedTipHash" => {
                    self.tip_reads.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({"selectedTipHash":cursor}))
                }
                "getVirtualChainFromBlock"
                    if request["startHash"] == anchor
                        && request["includeAcceptedTransactionIds"] == true =>
                {
                    let mut blocks = vec![accepting, cursor];
                    if self.scans.fetch_add(1, Ordering::SeqCst) > 0 {
                        blocks.push("dd".repeat(32));
                    }
                    Ok(cursor_page(blocks))
                }
                "getVirtualChainFromBlock"
                    if request["startHash"] == cursor
                        && request["includeAcceptedTransactionIds"] == false =>
                {
                    self.orphan_checks.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({"addedChainBlockHashes":[],"removedChainBlockHashes":[]}))
                }
                "getBlock" if request["hash"] == accepting => {
                    Ok(json!({"block":{"header":{"daaScore":"42"}}}))
                }
                _ => anyhow::bail!("unexpected RPC method"),
            }
        }
    }

    #[test]
    fn cursor_proof_accepts_same_block_when_tip_moves_past_cursor() {
        let rpc = CursorPastSampledTip {
            tip_reads: AtomicUsize::new(0),
            scans: AtomicUsize::new(0),
            orphan_checks: AtomicUsize::new(0),
        };
        let proof = find_accepted_through_cursor(
            &rpc,
            &"aa".repeat(32),
            &"ee".repeat(32),
            &"cc".repeat(32),
        )
        .unwrap()
        .unwrap();
        assert_eq!(proof.accepting_block, "bb".repeat(32));
        assert_eq!(proof.acceptance_daa_score, 42);
        assert_eq!(rpc.scans.load(Ordering::SeqCst), 2);
        assert_eq!(rpc.orphan_checks.load(Ordering::SeqCst), 2);
        assert_eq!(rpc.tip_reads.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn cursor_proof_rejects_cursor_removed_during_scan() {
        let anchor = "aa".repeat(32);
        let cursor = "cc".repeat(32);
        let orphaned = CursorProofRpc {
            page: cursor_page(vec!["bb".repeat(32), cursor.clone(), "dd".repeat(32)]),
            orphaned: true,
        };
        assert!(
            find_accepted_through_cursor(&orphaned, &anchor, &"ee".repeat(32), &cursor).is_err()
        );

        let missing = CursorProofRpc {
            page: cursor_page(vec!["bb".repeat(32), "dd".repeat(32)]),
            orphaned: false,
        };
        assert!(
            find_accepted_through_cursor(&missing, &anchor, &"ee".repeat(32), &cursor).is_err()
        );
    }

    struct OrphanProofRpc {
        response: Value,
    }

    impl Rpc for OrphanProofRpc {
        fn call(&self, method: &str, request: &Value) -> Result<Value> {
            match method {
                "getVirtualChainFromBlock" => {
                    ensure!(request["startHash"] == "aa".repeat(32), "wrong start hash");
                    ensure!(
                        request["includeAcceptedTransactionIds"] == false,
                        "unexpected acceptance IDs"
                    );
                    Ok(self.response.clone())
                }
                _ => anyhow::bail!("unexpected RPC method"),
            }
        }
    }

    #[test]
    fn orphan_proof_distinguishes_selected_and_removed_accepting_block() {
        let block = "aa".repeat(32);
        let selected = OrphanProofRpc {
            response: json!({
                "removedChainBlockHashes":[],
                "addedChainBlockHashes":["bb".repeat(32)]
            }),
        };
        assert!(!accepting_block_orphaned(&selected, &block).unwrap());

        let orphan = OrphanProofRpc {
            response: json!({
                "removedChainBlockHashes":[block.clone()],
                "addedChainBlockHashes":["bb".repeat(32)]
            }),
        };
        assert!(accepting_block_orphaned(&orphan, &block).unwrap());
    }

    #[test]
    fn orphan_proof_rejects_malformed_removed_path() {
        let block = "aa".repeat(32);
        let wrong_start = OrphanProofRpc {
            response: json!({
                "removedChainBlockHashes":["bb".repeat(32)],
                "addedChainBlockHashes":[]
            }),
        };
        assert!(accepting_block_orphaned(&wrong_start, &block).is_err());

        let duplicate = OrphanProofRpc {
            response: json!({
                "removedChainBlockHashes":[block.clone(),block.clone()],
                "addedChainBlockHashes":[]
            }),
        };
        assert!(accepting_block_orphaned(&duplicate, &block).is_err());

        let oversized = OrphanProofRpc {
            response: json!({
                "removedChainBlockHashes":std::iter::once(block.clone())
                    .chain((0..MAX_BRANCH).map(|id| format!("{id:064x}")))
                    .collect::<Vec<_>>(),
                "addedChainBlockHashes":[]
            }),
        };
        assert!(accepting_block_orphaned(&oversized, &block).is_err());

        let multiple_removed = OrphanProofRpc {
            response: json!({
                "removedChainBlockHashes":[block.clone(),"bb".repeat(32)],
                "addedChainBlockHashes":[]
            }),
        };
        assert!(accepting_block_orphaned(&multiple_removed, &block).unwrap());
    }

    struct SlowTip;

    impl Rpc for SlowTip {
        fn call(&self, method: &str, _: &Value) -> Result<Value> {
            ensure!(method == "getSelectedTipHash", "unexpected RPC method");
            std::thread::sleep(Duration::from_millis(15));
            Ok(json!({"selectedTipHash":"aa".repeat(32)}))
        }
    }

    #[test]
    fn scan_has_monotonic_wall_clock_budget() {
        let error = scan_with_budget(
            &SlowTip,
            &"aa".repeat(32),
            &"bb".repeat(32),
            Duration::from_millis(1),
            None,
        )
        .unwrap_err();
        assert!(error.to_string().contains("timed out"));
    }

    struct TipMovesDuringPage;

    impl Rpc for TipMovesDuringPage {
        fn call(&self, method: &str, request: &Value) -> Result<Value> {
            let anchor = "aa".repeat(32);
            let tip = "bb".repeat(32);
            let newer = "cc".repeat(32);
            let txid = "dd".repeat(32);
            match method {
                "getSelectedTipHash" => Ok(json!({"selectedTipHash":tip})),
                "getVirtualChainFromBlock" if request["startHash"] == anchor => Ok(json!({
                    "addedChainBlockHashes":[tip.clone(),newer],
                    "removedChainBlockHashes":[],
                    "acceptedTransactionIds":[
                        {"acceptingBlockHash":tip,"acceptedTransactionIds":[txid]},
                        {"acceptingBlockHash":"cc".repeat(32),"acceptedTransactionIds":[]}
                    ]
                })),
                "getVirtualChainFromBlock" => Ok(json!({
                    "addedChainBlockHashes":[],
                    "removedChainBlockHashes":[],
                    "acceptedTransactionIds":[]
                })),
                _ => anyhow::bail!("unexpected RPC method"),
            }
        }
    }

    #[test]
    fn scan_finds_acceptance_when_page_passes_sampled_tip() {
        let accepted = scan(&TipMovesDuringPage, &"aa".repeat(32), &"dd".repeat(32))
            .expect("the sampled tip is present in the selected page");
        assert_eq!(accepted, Some("bb".repeat(32)));
    }

    struct SampledTipDisappears {
        tip_reads: AtomicUsize,
    }

    impl Rpc for SampledTipDisappears {
        fn call(&self, method: &str, request: &Value) -> Result<Value> {
            let anchor = "aa".repeat(32);
            let old_tip = "bb".repeat(32);
            let new_tip = "cc".repeat(32);
            match method {
                "getSelectedTipHash" => {
                    let read = self.tip_reads.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({"selectedTipHash":if read == 0 {old_tip} else {new_tip}}))
                }
                "getVirtualChainFromBlock" if request["startHash"] == anchor => Ok(json!({
                    "addedChainBlockHashes":[new_tip.clone()],
                    "removedChainBlockHashes":[],
                    "acceptedTransactionIds":[{
                        "acceptingBlockHash":new_tip,"acceptedTransactionIds":[]
                    }]
                })),
                "getVirtualChainFromBlock" => Ok(json!({
                    "addedChainBlockHashes":[],
                    "removedChainBlockHashes":[],
                    "acceptedTransactionIds":[]
                })),
                _ => anyhow::bail!("unexpected RPC method"),
            }
        }
    }

    #[test]
    fn scan_resolves_no_acceptance_when_sampled_tip_disappears() {
        let rpc = SampledTipDisappears {
            tip_reads: AtomicUsize::new(0),
        };
        let result = scan(&rpc, &"aa".repeat(32), &"dd".repeat(32)).unwrap();
        assert_eq!(result, None);
    }

    struct ReorgRemovesCandidate {
        tip_reads: AtomicUsize,
    }

    impl Rpc for ReorgRemovesCandidate {
        fn call(&self, method: &str, request: &Value) -> Result<Value> {
            let anchor = "aa".repeat(32);
            let orphan = "bb".repeat(32);
            let old_tip = "cc".repeat(32);
            let new_tip = "dd".repeat(32);
            let txid = "ee".repeat(32);
            match method {
                "getSelectedTipHash" => {
                    let read = self.tip_reads.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({"selectedTipHash":if read == 0 {old_tip} else {new_tip}}))
                }
                "getVirtualChainFromBlock" if request["startHash"] == anchor => Ok(json!({
                    "addedChainBlockHashes":[orphan.clone()],
                    "removedChainBlockHashes":[],
                    "acceptedTransactionIds":[{
                        "acceptingBlockHash":orphan,"acceptedTransactionIds":[txid]
                    }]
                })),
                "getVirtualChainFromBlock" if request["startHash"] == orphan => Ok(json!({
                    "addedChainBlockHashes":[new_tip.clone()],
                    "removedChainBlockHashes":[orphan],
                    "acceptedTransactionIds":[{
                        "acceptingBlockHash":new_tip,"acceptedTransactionIds":[]
                    }]
                })),
                "getVirtualChainFromBlock" if request["startHash"] == new_tip => Ok(json!({
                    "addedChainBlockHashes":[],
                    "removedChainBlockHashes":[],
                    "acceptedTransactionIds":[]
                })),
                _ => anyhow::bail!("unexpected RPC method"),
            }
        }
    }

    #[test]
    fn scan_does_not_confirm_candidate_removed_by_reorg() {
        let rpc = ReorgRemovesCandidate {
            tip_reads: AtomicUsize::new(0),
        };
        let result = scan(&rpc, &"aa".repeat(32), &"ee".repeat(32)).unwrap();
        assert_eq!(result, None);
    }

    #[test]
    fn scan_ignores_acceptance_beyond_sampled_tip() {
        let tip = "bb".repeat(32);
        let newer = "cc".repeat(32);
        let txid = "dd".repeat(32);
        let page = json!({
            "addedChainBlockHashes":[tip.clone(),newer.clone()],
            "removedChainBlockHashes":[],
            "acceptedTransactionIds":[
                {"acceptingBlockHash":tip.clone(),"acceptedTransactionIds":[]},
                {"acceptingBlockHash":newer,"acceptedTransactionIds":[txid.clone()]}
            ]
        });
        let (_, accepted, _, reached_tip) = scan_batch(&page, &txid, &tip).unwrap();
        assert!(reached_tip);
        assert_eq!(accepted, None);
    }

    struct StalledEmptyPage {
        pages: AtomicUsize,
    }

    impl Rpc for StalledEmptyPage {
        fn call(&self, method: &str, _: &Value) -> Result<Value> {
            match method {
                "getSelectedTipHash" => Ok(json!({"selectedTipHash":"bb".repeat(32)})),
                "getVirtualChainFromBlock" => {
                    self.pages.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({
                        "addedChainBlockHashes":[],
                        "removedChainBlockHashes":[],
                        "acceptedTransactionIds":[]
                    }))
                }
                _ => anyhow::bail!("unexpected RPC method"),
            }
        }
    }

    #[test]
    fn scan_bounds_repeated_empty_pages_away_from_tip() {
        let rpc = StalledEmptyPage {
            pages: AtomicUsize::new(0),
        };
        assert!(scan(&rpc, &"aa".repeat(32), &"cc".repeat(32)).is_err());
        assert!(rpc.pages.load(Ordering::SeqCst) <= 3);
    }

    struct EmptyPageAtFreshTip {
        tip_reads: AtomicUsize,
        pages: AtomicUsize,
    }

    impl Rpc for EmptyPageAtFreshTip {
        fn call(&self, method: &str, request: &Value) -> Result<Value> {
            let anchor = "aa".repeat(32);
            let orphaned_tip = "bb".repeat(32);
            let current_tip = "cc".repeat(32);
            match method {
                "getSelectedTipHash" => {
                    let read = self.tip_reads.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({
                        "selectedTipHash":if read == 0 {orphaned_tip} else {current_tip}
                    }))
                }
                "getVirtualChainFromBlock" if request["startHash"] == anchor => {
                    self.pages.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({
                        "addedChainBlockHashes":[current_tip.clone()],
                        "removedChainBlockHashes":[],
                        "acceptedTransactionIds":[{
                            "acceptingBlockHash":current_tip,"acceptedTransactionIds":[]
                        }]
                    }))
                }
                "getVirtualChainFromBlock" if request["startHash"] == current_tip => {
                    self.pages.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({
                        "addedChainBlockHashes":[],
                        "removedChainBlockHashes":[],
                        "acceptedTransactionIds":[]
                    }))
                }
                _ => anyhow::bail!("unexpected RPC method"),
            }
        }
    }

    #[test]
    fn scan_resolves_empty_page_once_fresh_tip_matches_cursor() {
        let rpc = EmptyPageAtFreshTip {
            tip_reads: AtomicUsize::new(0),
            pages: AtomicUsize::new(0),
        };
        let result = scan(&rpc, &"aa".repeat(32), &"dd".repeat(32)).unwrap();
        assert_eq!(result, None);
        assert_eq!(rpc.pages.load(Ordering::SeqCst), 2);
        assert_eq!(rpc.tip_reads.load(Ordering::SeqCst), 2);
    }

    struct LongPagedScan {
        tip_reads: AtomicUsize,
        pages: AtomicUsize,
    }

    impl Rpc for LongPagedScan {
        fn call(&self, method: &str, request: &Value) -> Result<Value> {
            match method {
                "getSelectedTipHash" => {
                    self.tip_reads.fetch_add(1, Ordering::SeqCst);
                    let tip = if self.pages.load(Ordering::SeqCst) < 5 {
                        "ff".repeat(32)
                    } else {
                        format!("{:064x}", 4)
                    };
                    Ok(json!({"selectedTipHash":tip}))
                }
                "getVirtualChainFromBlock" => {
                    let page = self.pages.fetch_add(1, Ordering::SeqCst);
                    let expected_start = format!("{:064x}", page);
                    ensure!(request["startHash"] == expected_start, "wrong page cursor");
                    if page == 4 {
                        return Ok(json!({
                            "addedChainBlockHashes":[],
                            "removedChainBlockHashes":[],
                            "acceptedTransactionIds":[]
                        }));
                    }
                    let next = format!("{:064x}", page + 1);
                    Ok(json!({
                        "addedChainBlockHashes":[next.clone()],
                        "removedChainBlockHashes":[],
                        "acceptedTransactionIds":[{
                            "acceptingBlockHash":next,"acceptedTransactionIds":[]
                        }]
                    }))
                }
                _ => anyhow::bail!("unexpected RPC method"),
            }
        }
    }

    #[test]
    fn scan_does_not_read_tip_after_each_nonempty_page() {
        let rpc = LongPagedScan {
            tip_reads: AtomicUsize::new(0),
            pages: AtomicUsize::new(0),
        };
        assert_eq!(
            scan(&rpc, &format!("{:064x}", 0), &"dd".repeat(32)).unwrap(),
            None
        );
        assert_eq!(rpc.pages.load(Ordering::SeqCst), 5);
        assert_eq!(rpc.tip_reads.load(Ordering::SeqCst), 2);
    }

    struct ConflictPageRpc {
        pages: Vec<Value>,
        page_reads: AtomicUsize,
        checked_blue_score: u64,
        orphaned: bool,
    }

    impl Rpc for ConflictPageRpc {
        fn call(&self, method: &str, request: &Value) -> Result<Value> {
            let accepting = "cc".repeat(32);
            match method {
                "getVirtualChainFromBlockV2" => {
                    ensure!(request["startHash"] == "aa".repeat(32), "wrong start");
                    ensure!(
                        request["minConfirmationCount"] == CONFLICT_CONFIRMATIONS,
                        "wrong confirmation depth"
                    );
                    let read = self.page_reads.fetch_add(1, Ordering::SeqCst);
                    Ok(self.pages[read.min(self.pages.len() - 1)].clone())
                }
                "getSelectedTipHash" => Ok(json!({"selectedTipHash":"ff".repeat(32)})),
                "getBlock" if request["hash"] == "ff".repeat(32) => Ok(json!({
                    "block":{"header":{"blueScore":self.checked_blue_score}}
                })),
                "getVirtualChainFromBlock" if request["startHash"] == accepting => Ok(json!({
                    "removedChainBlockHashes":if self.orphaned {vec![accepting]} else {vec![]},
                    "addedChainBlockHashes":[]
                })),
                _ => anyhow::bail!("unexpected RPC method"),
            }
        }
    }

    fn conflict_page(spender: &str, removed: Vec<String>) -> Value {
        let accepting = "cc".repeat(32);
        json!({
            "removedChainBlockHashes":removed,
            "addedChainBlockHashes":[accepting.clone()],
            "chainBlockAcceptedTransactions":[{
                "chainBlockHeader":{"hash":accepting,"blueScore":1000},
                "acceptedTransactions":[{
                    "verboseData":{"transactionId":spender},
                    "inputs":[{"previousOutpoint":{
                        "transactionId":"11".repeat(32),"index":0
                    }}],
                    "outputs":[]
                }]
            }]
        })
    }

    #[test]
    fn selected_conflict_proof_is_available_after_ten_blue_scores() {
        let page = conflict_page(&"33".repeat(32), vec![]);
        let rpc = ConflictPageRpc {
            pages: vec![page.clone(), page],
            page_reads: AtomicUsize::new(0),
            checked_blue_score: 1011,
            orphaned: false,
        };
        let result = scan_selected_head_conflict(
            &rpc,
            &"aa".repeat(32),
            &"22".repeat(32),
            &format!("{}:0", "11".repeat(32)),
        );
        assert!(result.unwrap().conflict.is_some());
    }

    #[test]
    fn selected_conflict_follows_replacement_branch_and_proves_other_spender() {
        let page = conflict_page(&"33".repeat(32), vec!["aa".repeat(32)]);
        let rpc = ConflictPageRpc {
            pages: vec![page.clone(), page],
            page_reads: AtomicUsize::new(0),
            checked_blue_score: 1001 + CONFLICT_CONFIRMATIONS,
            orphaned: false,
        };
        let result = scan_selected_head_conflict(
            &rpc,
            &"aa".repeat(32),
            &"22".repeat(32),
            &format!("{}:0", "11".repeat(32)),
        )
        .unwrap();
        assert_eq!(result.cursor, "cc".repeat(32));
        let proof = result.conflict.unwrap();
        assert_eq!(proof.spender_txid, "33".repeat(32));
        assert_eq!(proof.spent_outpoint, format!("{}:0", "11".repeat(32)));
        assert_eq!(proof.accepting_block, "cc".repeat(32));
        assert_eq!(proof.acceptance_blue_score, 1000);
        assert_eq!(proof.checked_blue_score, 1001 + CONFLICT_CONFIRMATIONS);
        assert_eq!(rpc.page_reads.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn selected_conflict_rejects_shallow_or_changed_spend() {
        let page = conflict_page(&"33".repeat(32), vec![]);
        let depth = CONFLICT_CONFIRMATIONS;
        let shallow = ConflictPageRpc {
            pages: vec![page.clone(), page.clone()],
            page_reads: AtomicUsize::new(0),
            checked_blue_score: 1000 + depth,
            orphaned: false,
        };
        assert!(
            scan_selected_head_conflict(
                &shallow,
                &"aa".repeat(32),
                &"22".repeat(32),
                &format!("{}:0", "11".repeat(32)),
            )
            .is_err()
        );
        let changed = ConflictPageRpc {
            pages: vec![page, conflict_page(&"44".repeat(32), vec![])],
            page_reads: AtomicUsize::new(0),
            checked_blue_score: 1001 + depth,
            orphaned: false,
        };
        assert!(
            scan_selected_head_conflict(
                &changed,
                &"aa".repeat(32),
                &"22".repeat(32),
                &format!("{}:0", "11".repeat(32)),
            )
            .is_err()
        );
    }

    #[test]
    fn selected_conflict_allows_new_mature_blocks_after_first_view() {
        let first = conflict_page(&"33".repeat(32), vec![]);
        let mut second = first.clone();
        second["addedChainBlockHashes"]
            .as_array_mut()
            .unwrap()
            .push(json!("dd".repeat(32)));
        second["chainBlockAcceptedTransactions"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "chainBlockHeader":{"hash":"dd".repeat(32),"blueScore":1001},
                "acceptedTransactions":[]
            }));
        let rpc = ConflictPageRpc {
            pages: vec![first, second],
            page_reads: AtomicUsize::new(0),
            checked_blue_score: 1001 + CONFLICT_CONFIRMATIONS,
            orphaned: false,
        };
        let page = scan_selected_head_conflict(
            &rpc,
            &"aa".repeat(32),
            &"22".repeat(32),
            &format!("{}:0", "11".repeat(32)),
        )
        .unwrap();
        assert_eq!(page.cursor, "cc".repeat(32));
        assert_eq!(page.conflict.unwrap().spender_txid, "33".repeat(32));
    }

    #[test]
    fn selected_conflict_never_treats_own_tx_or_orphan_as_other_spend() {
        let own = conflict_page(&"22".repeat(32), vec![]);
        let score = 1001 + CONFLICT_CONFIRMATIONS;
        for (page, orphaned, own_spend) in [
            (own, false, true),
            (conflict_page(&"33".repeat(32), vec![]), true, false),
        ] {
            let rpc = ConflictPageRpc {
                pages: vec![page.clone(), page],
                page_reads: AtomicUsize::new(0),
                checked_blue_score: score,
                orphaned,
            };
            let error = scan_selected_head_conflict(
                &rpc,
                &"aa".repeat(32),
                &"22".repeat(32),
                &format!("{}:0", "11".repeat(32)),
            )
            .unwrap_err();
            assert_eq!(error.is::<OwnTransactionAccepted>(), own_spend);
        }
    }

    #[test]
    fn receipt_conflict_requires_an_actual_input_and_accepts_multiple_spends_by_one_tx() {
        let mut page = conflict_page(&"33".repeat(32), vec![]);
        let inputs = page["chainBlockAcceptedTransactions"][0]["acceptedTransactions"][0]["inputs"]
            .as_array_mut()
            .unwrap();
        inputs.push(json!({"previousOutpoint":{"transactionId":"44".repeat(32),"index":1}}));
        let rpc = ConflictPageRpc {
            pages: vec![page.clone(), page],
            page_reads: AtomicUsize::new(0),
            checked_blue_score: 1011,
            orphaned: false,
        };
        let actual = vec![
            format!("{}:0", "11".repeat(32)),
            format!("{}:1", "44".repeat(32)),
        ];
        let proof = scan_selected_input_conflict(&rpc, &"aa".repeat(32), &"22".repeat(32), &actual)
            .unwrap()
            .conflict
            .unwrap();
        assert_eq!(proof.spent_outpoint, actual[0]);
        let unrelated = vec![format!("{}:0", "55".repeat(32))];
        assert!(
            scan_selected_input_conflict(&rpc, &"aa".repeat(32), &"22".repeat(32), &unrelated)
                .unwrap()
                .conflict
                .is_none()
        );
    }

    #[test]
    fn receipt_conflict_detects_non_head_token_input() {
        let mut page = conflict_page(&"33".repeat(32), vec![]);
        page["chainBlockAcceptedTransactions"][0]["acceptedTransactions"][0]["inputs"][0]["previousOutpoint"] =
            json!({"transactionId":"44".repeat(32),"index":1});
        let rpc = ConflictPageRpc {
            pages: vec![page.clone(), page],
            page_reads: AtomicUsize::new(0),
            checked_blue_score: 1011,
            orphaned: false,
        };
        let actual = vec![
            format!("{}:0", "11".repeat(32)),
            format!("{}:1", "44".repeat(32)),
        ];
        let proof = scan_selected_input_conflict(&rpc, &"aa".repeat(32), &"22".repeat(32), &actual)
            .unwrap()
            .conflict
            .unwrap();
        assert_eq!(proof.spent_outpoint, actual[1]);
    }
}
