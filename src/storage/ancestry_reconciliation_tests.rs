use super::*;

fn family() -> Result<(Store, Value, Value)> {
    let store = Store::open(Path::new(":memory:"), None)?;
    let parent = intent(&h(20), 0, 1000)?;
    let mut child = intent(field(&parent, "txid")?, 0, 900)?;
    child["input_utxos"] = json!([{
        "outpoint":{"transactionId":parent["txid"],"index":0},
        "utxoEntry":{"amount":"1000","scriptPublicKey":parent["transaction"]["outputs"][0]["scriptPublicKey"],
            "blockDaaScore":"100","isCoinbase":false,"covenantId":null}
    }]);
    store_intent(&store, &parent, "submitted")?;
    store_intent(&store, &child, "submitted")?;
    store.apply_scan(&json!({"cursor":h(10),"scan_anchors":[h(10)]}))?;
    store.apply_scan(&json!({"cursor":h(11),"scan_anchors":[h(11)],
        "accepted_txids":[child["txid"]],"fifty_events":[event(&child,11)]}))?;
    // Model an existing stale journal after a conservative reorganization.
    store.db.execute(
        "UPDATE wallet_transactions SET status='submitted' WHERE txid=?",
        [field(&parent, "txid")?],
    )?;
    let mut markers = store.confirmation_anchors()?;
    markers.remove(field(&parent, "txid")?);
    store.set_confirmation_anchors(&markers)?;
    Ok((store, parent, child))
}

#[test]
fn accepted_child_reconciles_consumed_parent_without_changing_frozen_intent() -> Result<()> {
    let (store, parent, child) = family()?;
    assert_eq!(status(&store, &parent)?, "submitted");
    assert_eq!(status(&store, &child)?, "confirmed");
    assert_eq!(store.reconcile_fifty_ancestors()?, 1);
    assert_eq!(status(&store, &parent)?, "confirmed");
    assert_eq!(
        store.wallet_transaction(field(&parent, "txid")?)?.unwrap()["payload"],
        parent
    );
    assert_eq!(
        store.confirmation_anchors()?.get(field(&parent, "txid")?),
        Some(&h(11))
    );
    assert_eq!(store.reconcile_fifty_ancestors()?, 0);
    Ok(())
}

#[test]
fn child_reorganization_revokes_inferred_parent_confirmation() -> Result<()> {
    let (store, parent, child) = family()?;
    assert_eq!(store.reconcile_fifty_ancestors()?, 1);
    let snapshot = store.recovery_snapshot()?;
    store.recover_reorg_verified(&h(11), &[h(11)], &h(10), &snapshot, &[], &[])?;
    assert_eq!(status(&store, &child)?, "submitted");
    assert_eq!(status(&store, &parent)?, "submitted");
    assert_eq!(store.reconcile_fifty_ancestors()?, 0);
    assert!(
        !store
            .confirmation_anchors()?
            .contains_key(field(&parent, "txid")?)
    );
    Ok(())
}

#[test]
fn unmarked_or_unretained_child_cannot_confirm_parent() -> Result<()> {
    for unretained in [false, true] {
        let (store, parent, child) = family()?;
        let markers = if unretained {
            BTreeMap::from([(field(&child, "txid")?.to_owned(), h(99))])
        } else {
            BTreeMap::new()
        };
        store.set_confirmation_anchors(&markers)?;
        assert_eq!(store.reconcile_fifty_ancestors()?, 0);
        assert_eq!(status(&store, &parent)?, "submitted");
    }
    Ok(())
}

#[test]
fn forged_child_identity_or_input_proof_cannot_confirm_parent() -> Result<()> {
    for corruption in 0..4 {
        let (store, parent, mut child) = family()?;
        match corruption {
            0 => child["transaction"]["outputs"][0]["amount"] = json!("899"),
            1 => child["input_utxos"][0]["utxoEntry"]["amount"] = json!("999"),
            2 => child["input_utxos"][0]["outpoint"]["index"] = json!(1),
            _ => child
                .as_object_mut()
                .unwrap()
                .remove("input_utxos")
                .map(|_| ())
                .unwrap(),
        }
        store.db.execute(
            "UPDATE wallet_transactions SET payload=? WHERE txid=?",
            params![canonical(&child)?, field(&child, "txid")?],
        )?;
        assert!(
            store.reconcile_fifty_ancestors().is_err(),
            "forged identity or missing input proof must fail closed"
        );
        assert_eq!(status(&store, &parent)?, "submitted");
        assert!(
            !store
                .confirmation_anchors()?
                .contains_key(field(&parent, "txid")?)
        );
    }
    Ok(())
}

#[test]
fn forged_parent_identity_cannot_borrow_a_real_child_confirmation() -> Result<()> {
    let (store, mut parent, _) = family()?;
    parent["transaction"]["outputs"][0]["amount"] = json!("1001");
    store.db.execute(
        "UPDATE wallet_transactions SET payload=? WHERE txid=?",
        params![canonical(&parent)?, field(&parent, "txid")?],
    )?;
    assert!(store.reconcile_fifty_ancestors().is_err());
    assert_eq!(status(&store, &parent)?, "submitted");
    Ok(())
}

fn archived_child_with_accepted_token() -> Result<(Store, Value, Value)> {
    use crate::fifty::{ChainCell, KAS, TOKEN_ACTOR};
    use argent_runtime::state;
    let store = Store::open(Path::new(":memory:"), None)?;
    let parent = intent(&h(20), 0, 2 * KAS)?;
    let mut child = intent(field(&parent, "txid")?, 0, KAS)?;
    child["input_utxos"] = json!([{
        "outpoint":{"transactionId":parent["txid"],"index":0},
        "utxoEntry":{"amount":(2*KAS).to_string(),"scriptPublicKey":parent["transaction"]["outputs"][0]["scriptPublicKey"],
            "blockDaaScore":"100","isCoinbase":false,"covenantId":null}
    }]);
    store_intent(&store, &parent, "submitted")?;
    store.apply_scan(&json!({"cursor":h(10),"scan_anchors":[h(10)]}))?;
    store.apply_scan(&json!({"cursor":h(11),"scan_anchors":[h(11)]}))?;
    let state = state! {
        amount:1i64,
        owner:hex::decode("79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798")?,
        owner_scheme:0u8,borrow_scheme:0u8,borrow_guard:vec![0u8;32],extension_commitment:vec![0u8;32]
    };
    let output =
        crate::fifty_v2::embedded()?
            .builder()?
            .genesis_output(TOKEN_ACTOR, state.clone(), KAS)?;
    child["transaction"]["outputs"][0] = json!({"amount":KAS.to_string(),
        "scriptPublicKey":{"version":output.script_public_key.version(),"scriptPublicKey":hex::encode(output.script_public_key.script())},
        "covenant":{"authorizingInput":0,"covenantId":crate::fifty::TOKEN}});
    let tx: Transaction =
        crate::chain::rpc::to_native_transaction(&child["transaction"])?.try_into()?;
    child["txid"] = json!(tx.id().to_string());
    store.retain_discovery_evidence(&child)?;
    // The local delivery row has gone, and the job is closed. Accepted cells
    // remain current chain facts, independently of archived payload hints.
    store.db.execute(
        "DELETE FROM wallet_transactions WHERE txid<>?",
        [field(&parent, "txid")?],
    )?;
    store.db.execute(
        "DELETE FROM fifty_receipts WHERE txid<>?",
        [field(&parent, "txid")?],
    )?;
    store.set_confirmation_anchors(&BTreeMap::new())?;
    let cell = ChainCell::from_tx(&tx, 0, 100, TOKEN_ACTOR, state)?;
    store.db.execute(
        "INSERT INTO fifty_cells VALUES(?,?,?, ?,NULL)",
        params![
            field(&child, "txid")?,
            0,
            canonical(&serde_json::to_value(cell)?)?,
            h(11)
        ],
    )?;
    Ok((store, parent, child))
}

#[test]
fn archived_child_with_accepted_cell_repairs_parent_after_job_and_delivery_prune() -> Result<()> {
    let (store, parent, _) = archived_child_with_accepted_token()?;
    assert_eq!(store.fifty_job_count()?, 0);
    assert_eq!(store.reconcile_fifty_ancestors()?, 1);
    assert_eq!(status(&store, &parent)?, "confirmed");
    assert_eq!(
        store.confirmation_anchors()?.get(field(&parent, "txid")?),
        Some(&h(11))
    );
    Ok(())
}

#[test]
fn archived_child_hint_without_current_matching_cell_cannot_confirm_parent() -> Result<()> {
    for corrupted in [false, true] {
        let (store, parent, child) = archived_child_with_accepted_token()?;
        if corrupted {
            let raw: String = store.db.query_row(
                "SELECT cell FROM fifty_cells WHERE txid=?",
                [field(&child, "txid")?],
                |r| r.get(0),
            )?;
            let mut cell: crate::fifty::ChainCell = serde_json::from_str(&raw)?;
            cell.utxo.amount += 1;
            store.db.execute(
                "UPDATE fifty_cells SET cell=? WHERE txid=?",
                params![
                    canonical(&serde_json::to_value(cell)?)?,
                    field(&child, "txid")?
                ],
            )?;
            assert!(store.reconcile_fifty_ancestors().is_err());
        } else {
            store.db.execute("DELETE FROM fifty_cells", [])?;
            assert_eq!(store.reconcile_fifty_ancestors()?, 0);
        }
        assert_eq!(status(&store, &parent)?, "submitted");
    }
    Ok(())
}

#[test]
fn removed_accepted_cell_revokes_archived_child_authority() -> Result<()> {
    let (store, parent, _) = archived_child_with_accepted_token()?;
    store.rewind_fifty(&[h(11)])?;
    assert_eq!(store.reconcile_fifty_ancestors()?, 0);
    assert_eq!(status(&store, &parent)?, "submitted");
    Ok(())
}
