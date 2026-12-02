//! Durable reward state tests. Contract/consensus execution is covered separately.
use oracle_node::storage::Store;
use serde_json::{Value, json};
use std::path::Path;
fn hash(n: u8) -> String {
    hex::encode([n; 32])
}
fn store() -> Store {
    Store::open(Path::new(":memory:"), None).unwrap()
}
fn head() -> Value {
    json!({"payment_id":hash(1),"job_txid":hash(1),"paid_keys":[],"closed":false,"state":{"remaining":30000000000u64},"utxo":{"outpoint":{"transactionId":hash(1),"index":3}}})
}
fn scan(s: &Store, anchor: u8, previous: Option<&str>, next: Value, tx: u8) -> anyhow::Result<()> {
    let old = s.reward_head(&hash(1))?.unwrap_or(Value::Null);
    let a = hash(anchor);
    let mut batch = json!({"cursor":a,"scan_anchors":[a],"accepted_txids":[hash(tx)],"reward_updates":[{"payment_id":hash(1),"txid":hash(tx),"anchor":a,"previous":old,"next":next}]});
    if previous.is_none() {
        batch["scan_anchors"] = json!([]);
    }
    s.apply_scan(&batch)
}
#[test]
fn reward_updates_and_cursor_roll_back_together_on_conflicting_head() {
    let s = store();
    s.set_cursor(&hash(10)).unwrap();
    scan(&s, 11, Some(&hash(10)), head(), 1).unwrap();
    let h = s.reward_head(&hash(1)).unwrap().unwrap();
    let bad = json!({"cursor":hash(12),"scan_anchors":[hash(12)],"accepted_txids":[hash(2)],"reward_updates":[{"payment_id":hash(1),"txid":hash(2),"anchor":hash(12),"previous":null,"next":head()}]});
    assert!(s.apply_scan(&bad).is_err());
    assert_eq!(s.get_cursor().unwrap(), Some(hash(11)));
    assert_eq!(s.reward_head(&hash(1)).unwrap(), Some(h));
}
#[test]
fn claim_intent_keeps_first_answer_and_never_replaces_frozen_signature() {
    let s = store();
    s.set_cursor(&hash(10)).unwrap();
    scan(&s, 11, Some(&hash(10)), head(), 1).unwrap();
    let n = hash(3);
    assert!(
        s.enqueue_reward_claim(&hash(1), &n, &json!({"round":0,"value":"2.000"}))
            .unwrap()
    );
    assert!(
        !s.enqueue_reward_claim(&hash(1), &n, &json!({"round":1,"value":"9"}))
            .unwrap()
    );
    assert_eq!(s.reward_claims().unwrap()[0]["answer"]["value"], "2.000");
    let p = json!({"txid":hash(4),"inputs":[{"txid":hash(9),"index":0}],"transaction":{"payload":"aa"}});
    s.freeze_reward_claim(&hash(1), &n, &head(), &p).unwrap();
    assert!(s.reserved_inputs().unwrap().contains(&(hash(9), 0)));
    let p2 = json!({"txid":hash(5),"inputs":[{"txid":hash(8),"index":0}]});
    assert!(s.freeze_reward_claim(&hash(1), &n, &head(), &p2).is_err());
    assert_eq!(s.reward_claims().unwrap()[0]["txid"], hash(4));
}
#[test]
fn verified_reorg_reconstructs_public_paid_set_and_keeps_frozen_attempt() {
    let s = store();
    s.set_cursor(&hash(10)).unwrap();
    s.apply_scan(&json!({"cursor":hash(11),"scan_anchors":[hash(11)]}))
        .unwrap();
    scan(&s, 12, Some(&hash(11)), head(), 1).unwrap();
    s.enqueue_reward_claim(&hash(1), &hash(3), &json!({"answer":1}))
        .unwrap();
    let p = json!({"txid":hash(4),"inputs":[{"txid":hash(9),"index":0}]});
    s.freeze_reward_claim(&hash(1), &hash(3), &head(), &p)
        .unwrap();
    let mut paid = head();
    paid["paid_keys"] = json!([hash(3)]);
    scan(&s, 13, Some(&hash(12)), paid.clone(), 2).unwrap();
    let snap = s.recovery_snapshot().unwrap();
    assert!(s.recover_reorg(&hash(13), &[hash(13)], &hash(12)).is_err());
    s.recover_reorg_verified(&hash(13), &[hash(13)], &hash(12), &snap, &[], &[])
        .unwrap();
    assert_eq!(s.reward_head(&hash(1)).unwrap(), Some(head()));
    assert_eq!(s.reward_claims().unwrap()[0]["status"], "frozen");
    assert!(s.reserved_inputs().unwrap().contains(&(hash(9), 0)));
}
#[test]
fn accepted_reward_origins_and_old_root_are_mandatory() {
    let s = store();
    s.set_cursor(&hash(10)).unwrap();
    let mut b = json!({"cursor":hash(11),"scan_anchors":[hash(11)],"accepted_txids":[],"reward_updates":[{"payment_id":hash(1),"txid":hash(1),"anchor":hash(11),"previous":null,"next":head()}]});
    assert!(s.apply_scan(&b).is_err());
    b["accepted_txids"] = json!([hash(1)]);
    b["reward_updates"][0]["anchor"] = hash(12).into();
    assert!(s.apply_scan(&b).is_err());
    assert_eq!(s.get_cursor().unwrap(), Some(hash(10)));
    assert!(s.reward_heads().unwrap().is_empty());
}
#[test]
fn accepted_competitor_releases_only_proven_loser_and_reorg_restores_bytes() {
    let s = store();
    s.set_cursor(&hash(10)).unwrap();
    s.apply_scan(&json!({"cursor":hash(11),"scan_anchors":[hash(11)]}))
        .unwrap();
    scan(&s, 12, Some(&hash(11)), head(), 1).unwrap();
    let node = hash(3);
    s.enqueue_reward_claim(&hash(1), &node, &json!({"answer":1}))
        .unwrap();
    let first = json!({"txid":hash(4),"inputs":[{"txid":hash(1),"index":3},{"txid":hash(9),"index":0}],"transaction":{"inputs":[{"previousOutpoint":{"transactionId":hash(1),"index":3}}],"payload":"original_signed_bytes"}});
    s.freeze_reward_claim(&hash(1), &node, &head(), &first)
        .unwrap();
    s.mark_wallet_transaction(&hash(4), "submitted").unwrap();
    let mut competing = head();
    competing["paid_keys"] = json!([hash(6)]);
    competing["utxo"]["outpoint"] = json!({"transactionId":hash(2),"index":2});
    scan(&s, 13, Some(&hash(12)), competing.clone(), 2).unwrap();
    assert_eq!(s.reward_claims().unwrap()[0]["status"], "pending");
    assert!(!s.reserved_inputs().unwrap().contains(&(hash(9), 0)));
    let second = json!({"txid":hash(5),"inputs":[{"txid":hash(2),"index":2},{"txid":hash(8),"index":0}],"transaction":{"inputs":[{"previousOutpoint":{"transactionId":hash(2),"index":2}}],"payload":"second_signed_bytes"}});
    s.freeze_reward_claim(&hash(1), &node, &competing, &second)
        .unwrap();
    // Simulate pruning the positively invalidated outbox row. Its immutable archive
    // still has to reconstruct the exact old transaction during a reorganization.
    s.prune_expired(0).unwrap();
    let snap = s.recovery_snapshot().unwrap();
    s.recover_reorg_verified(&hash(13), &[hash(13)], &hash(12), &snap, &[], &[])
        .unwrap();
    let reservations = s.reserved_inputs().unwrap();
    assert!(reservations.contains(&(hash(9), 0)) && reservations.contains(&(hash(8), 0)));
    let rows = s.wallet_transactions(None).unwrap();
    assert_eq!(
        rows.iter().find(|r| r["txid"] == hash(4)).unwrap()["payload"],
        first
    );
    assert_eq!(
        rows.iter().find(|r| r["txid"] == hash(5)).unwrap()["payload"],
        second
    );
}
#[test]
fn reorg_does_not_resurrect_claim_with_retained_cross_job_stake_spend() {
    let s = store();
    s.set_cursor(&hash(10)).unwrap();
    scan(&s, 11, Some(&hash(10)), head(), 1).unwrap();
    let n = hash(3);
    s.enqueue_reward_claim(&hash(1), &n, &json!({"answer":1}))
        .unwrap();
    let signed = json!({"txid":hash(4),"inputs":[{"txid":hash(1),"index":3},{"txid":hash(9),"index":0}],"transaction":{"inputs":[{"previousOutpoint":{"transactionId":hash(1),"index":3}},{"previousOutpoint":{"transactionId":hash(9),"index":0}}]}});
    s.freeze_reward_claim(&hash(1), &n, &head(), &signed)
        .unwrap();
    s.mark_wallet_transaction(&hash(4), "submitted").unwrap();
    // An independent job claim consumes the same node stake. It remains accepted
    // when a later payment-family competitor is removed by a reorganization.
    s.apply_scan(&json!({"cursor":hash(12),"scan_anchors":[hash(12)],"accepted_txids":[hash(7)],"reward_spends":[{"input":{"transactionId":hash(9),"index":0},"txid":hash(7),"anchor":hash(12)}]})).unwrap();
    assert_eq!(s.reward_claims().unwrap()[0]["status"], "pending");
    let mut competing = head();
    competing["paid_keys"] = json!([hash(6)]);
    scan(&s, 13, Some(&hash(12)), competing, 2).unwrap();
    let snap = s.recovery_snapshot().unwrap();
    s.recover_reorg_verified(&hash(13), &[hash(13)], &hash(12), &snap, &[], &[])
        .unwrap();
    assert_eq!(s.reward_head(&hash(1)).unwrap(), Some(head()));
    assert_eq!(s.reward_claims().unwrap()[0]["status"], "pending");
    assert!(!s.reserved_inputs().unwrap().contains(&(hash(9), 0)));
    assert_eq!(s.prepared_transaction(&hash(4)).unwrap(), Some(signed));
}
#[test]
fn finalized_journal_is_compacted_but_open_head_and_uncertain_signature_survive() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.sqlite3");
    let s = Store::open(&path, None).unwrap();
    s.set_cursor(&hash(10)).unwrap();
    scan(&s, 11, Some(&hash(10)), head(), 1).unwrap();
    s.enqueue_reward_claim(&hash(1), &hash(3), &json!({"answer":1}))
        .unwrap();
    let signed = json!({"txid":hash(4),"inputs":[{"txid":hash(9),"index":0}]});
    s.freeze_reward_claim(&hash(1), &hash(3), &head(), &signed)
        .unwrap();
    let anchors = (20u16..276)
        .map(|n| format!("{n:064x}"))
        .collect::<Vec<_>>();
    let cursor = anchors.last().unwrap().clone();
    s.apply_scan(&json!({"cursor":cursor,"scan_anchors":anchors}))
        .unwrap();
    s.prune_expired(0).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM reward_events", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM reward_attempts", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(s.reward_head(&hash(1)).unwrap(), Some(head()));
    assert!(s.reserved_inputs().unwrap().contains(&(hash(9), 0)));
    assert_eq!(s.prepared_transaction(&hash(4)).unwrap(), Some(signed));
}
