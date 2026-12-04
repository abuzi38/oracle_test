//! Synthetic signed-intent identities and accepted-chain provenance, no RPC.
use super::*;
use kaspa_consensus_core::tx::Transaction;

fn h(value: u64) -> String {
    format!("{value:064x}")
}
fn intent(previous: &str, index: u32, amount: u64) -> Result<Value> {
    let transaction = json!({
        "version":0,
        "inputs":[{"previousOutpoint":{"transactionId":previous,"index":index},
            "signatureScript":"", "sequence":"0", "sigOpCount":1,"computeBudget":0}],
        "outputs":[{"amount":amount.to_string(),
            "scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{}ac", h(900))}}],
        "lockTime":"0", "subnetworkId":"00".repeat(20), "gas":"0", "payload":"", "mass":"0"
    });
    let native: Transaction = crate::chain::rpc::to_native_transaction(&transaction)?.try_into()?;
    Ok(
        json!({"fifty_fixture":true,"txid":native.id().to_string(),"transaction":transaction,
        "inputs":[{"txid":previous,"index":index}]}),
    )
}
fn store_intent(store: &Store, payload: &Value, status: &str) -> Result<()> {
    store.db.execute(
        "INSERT INTO wallet_transactions VALUES(?,?,?)",
        params![field(payload, "txid")?, canonical(payload)?, status],
    )?;
    store.db.execute(
        "INSERT INTO fifty_receipts VALUES(?,?,?)",
        params![h(1), h(900), field(payload, "txid")?],
    )?;
    Ok(())
}
fn event(payload: &Value, anchor: u64) -> Value {
    json!({"txid":payload["txid"],"accepting_block":h(anchor),"transaction":payload["transaction"]})
}
fn status(store: &Store, payload: &Value) -> Result<String> {
    Ok(
        store.wallet_transaction(field(payload, "txid")?)?.unwrap()["status"]
            .as_str()
            .unwrap()
            .into(),
    )
}

#[test]
fn actual_acceptance_anchor_survives_unrelated_batch_tip_reorganization() -> Result<()> {
    let store = Store::open(Path::new(":memory:"), None)?;
    let parent = intent(&h(20), 0, 1000)?;
    store_intent(&store, &parent, "submitted")?;
    store.apply_scan(&json!({"cursor":h(10),"scan_anchors":[h(10)]}))?;
    store.apply_scan(&json!({"cursor":h(12),"scan_anchors":[h(11),h(12)],
        "accepted_txids":[parent["txid"]],"fifty_events":[event(&parent,11)]}))?;
    assert_eq!(
        store.confirmation_anchors()?.get(field(&parent, "txid")?),
        Some(&h(11)),
        "acceptance belongs to its actual block, not the later batch cursor"
    );
    let snapshot = store.recovery_snapshot()?;
    store.recover_reorg_verified(&h(12), &[h(12)], &h(11), &snapshot, &[], &[])?;
    assert_eq!(status(&store, &parent)?, "confirmed");
    Ok(())
}

#[test]
fn fifty_confirmation_refuses_missing_or_mismatched_event_provenance() -> Result<()> {
    for wrong in [None, Some(99)] {
        let store = Store::open(Path::new(":memory:"), None)?;
        let parent = intent(&h(20), 0, 1000)?;
        store_intent(&store, &parent, "submitted")?;
        let mut batch =
            json!({"cursor":h(11),"scan_anchors":[h(11)],"accepted_txids":[parent["txid"]]});
        if let Some(anchor) = wrong {
            batch["fifty_events"] = json!([event(&parent, anchor)]);
        }
        assert!(
            store.apply_scan(&batch).is_err(),
            "Fifty confirmation requires an actual accepted event"
        );
        assert_eq!(status(&store, &parent)?, "submitted");
        assert!(store.confirmation_anchors()?.is_empty());
    }
    Ok(())
}

#[path = "ancestry_reconciliation_tests.rs"]
mod reconciliation;
