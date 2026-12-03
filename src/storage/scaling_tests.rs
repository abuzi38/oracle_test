use super::*;
use std::time::Instant;
fn h(n: u64) -> String {
    format!("{n:064x}")
}

#[test]
fn event_lookup_uses_outpoint_index_and_matches_full_scan() -> Result<()> {
    let store = Store::open(Path::new(":memory:"), None)?;
    store.write(|| {
        for id in 1..=4000 {
            let raw = canonical(
                &json!({"job":{"outpoint":{"transactionId":h(id),"index":0}},
                "manifest":{"profile":crate::fifty_manifest::PROFILE_V2,"query_at":100},
                "genesis_txid":h(10_000+id),"fixture_data":"x".repeat(4096)}),
            )?;
            store.db.execute(
                "INSERT INTO fifty_heads VALUES(?,?,'ready',?)",
                params![h(id), raw, h(9999)],
            )?;
        }
        Ok(())
    })?;
    let wanted = BTreeSet::from([h(3), h(3999)]);
    let events: Vec<_> = wanted
        .iter()
        .map(|id| {
            json!({"transaction":{"inputs":[
                {"previousOutpoint":{"transactionId":id,"index":0}},
                {"previousOutpoint":{"transactionId":id,"index":0}},
            ]}})
        })
        .collect();
    let start = Instant::now();
    let old: Vec<_> = store
        .fifty_jobs()?
        .into_iter()
        .filter(|r| wanted.contains(r["job_id"].as_str().unwrap()))
        .collect();
    let full_us = start.elapsed().as_micros();
    let start = Instant::now();
    let indexed = store.fifty_heads_for_events(&events)?;
    let indexed_us = start.elapsed().as_micros();
    assert_eq!(indexed, old);
    assert_eq!(indexed.len(), 2);
    assert!(store.fifty_heads_for_events(&[])?.is_empty());
    let plan:String=store.db.query_row(
        "EXPLAIN QUERY PLAN SELECT job_id FROM fifty_heads WHERE \
         json_extract(record,'$.job.outpoint.transactionId')=? AND json_extract(record,'$.job.outpoint.index')=?",
        params![h(3),0],|r|r.get(3),
    )?;
    assert!(plan.contains("fifty_heads_outpoint"), "{plan}");
    eprintln!("event_lookup_heads=4000 matched=2 full_load_us={full_us} indexed_us={indexed_us}");
    Ok(())
}

#[test]
fn accepted_cell_reconciliation_reads_only_pending_and_matching_history() -> Result<()> {
    let store = Store::open(Path::new(":memory:"), None)?;
    for (id, status) in [(1, "confirmed"), (2, "expired")] {
        // A corrupt unrelated historical payload must not be decoded on every
        // accepted batch. A matching replay must still read and validate it.
        store.db.execute(
            "INSERT INTO wallet_transactions VALUES(?,'invalid historical JSON',?)",
            params![h(id), status],
        )?;
        store.db.execute(
            "INSERT INTO fifty_receipts VALUES(?,?,?)",
            params![h(100 + id), h(200), h(id)],
        )?;
    }
    let event = |id| {
        json!({"txid":h(id),"accepting_block":h(900),
        "transaction":{"inputs":[]}})
    };
    store.apply_fifty_cells(&[])?;
    store.apply_fifty_cells(&[event(3)])?;
    for id in 1..=2 {
        assert!(store.apply_fifty_cells(&[event(id)]).is_err());
        store.db.execute(
            "UPDATE wallet_transactions SET payload='{}' WHERE txid=?",
            [h(id)],
        )?;
        store.apply_fifty_cells(&[event(id)])?;
    }
    Ok(())
}

#[test]
fn full_explicit_cell_budget_allows_exact_replay_but_rejects_growth() -> Result<()> {
    use argent_runtime::state;
    use kaspa_consensus_core::{
        subnets::SUBNETWORK_ID_NATIVE,
        tx::{GenesisCovenantGroup, Transaction, TransactionInput, TransactionOutpoint},
    };
    let store = Store::open(Path::new(":memory:"), Some(json!({"max_wallet_cells":1})))?;
    let state = state! {amount:1i64,owner:vec![1u8;32],owner_scheme:0u8,
    borrow_scheme:0u8,borrow_guard:vec![0u8;32],extension_commitment:vec![0u8;32]};
    let adapter = crate::fifty_v2::embedded()?;
    for tag in 1..=2u8 {
        let output = adapter.builder()?.genesis_output(
            crate::fifty::TOKEN_ACTOR,
            state.clone(),
            crate::fifty::KAS,
        )?;
        let mut tx = Transaction::new(
            1,
            vec![TransactionInput::new(
                TransactionOutpoint::new([tag; 32].into(), 0),
                vec![],
                0,
                0,
            )],
            vec![output],
            0,
            SUBNETWORK_ID_NATIVE,
            0,
            vec![],
        );
        tx.populate_genesis_covenants(&[GenesisCovenantGroup::new(0, vec![0])])?;
        tx.finalize();
        let txid = tx.id().to_string();
        let payload = canonical(&json!({"next_states":[[0,crate::fifty::TOKEN_ACTOR,state]]}))?;
        store.db.execute(
            "INSERT INTO wallet_transactions VALUES(?,?,'confirmed')",
            params![txid, payload],
        )?;
        store.db.execute(
            "INSERT INTO fifty_receipts VALUES(?,?,?)",
            params![h(tag as u64), h(900), txid],
        )?;
        let event = json!({"txid":txid,"accepting_block":h(900),
            "transaction":crate::wallet::native::rpc(&tx)});
        if tag == 1 {
            store.apply_fifty_cells(std::slice::from_ref(&event))?;
            let original = store.fifty_cells()?;
            assert_eq!(original.len(), 1);
            store.apply_fifty_cells(&[event])?;
            assert_eq!(store.fifty_cells()?, original);
        } else {
            assert!(
                store
                    .apply_fifty_cells(&[event])
                    .unwrap_err()
                    .to_string()
                    .contains("cell archive capacity")
            );
            assert_eq!(store.fifty_cells()?.len(), 1);
        }
    }
    Ok(())
}
