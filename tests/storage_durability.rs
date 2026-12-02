#[path = "support/attested_job.rs"]
mod attested_job;
use oracle_node::storage::{Store, due_rounds};
use serde_json::{Value, json};
fn manifest() -> Value {
    oracle_node::job_builder::make_manifest(&json!({"name":"Storage fixture","query_at":1800000000u64,"sources":[{"url":"https://api.example.com/value","profile":"get-json/1","select":{"kind":"pointer","path":"/value"},"as":"json","stamp":null}]}),"1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f",1800000000,&"22".repeat(32)).unwrap()
}
fn retain_descriptor(store: &Store, id: &str) {
    store.save_wallet_transaction(&json!({"txid":id,"inputs":[],"stake_state":{"protocol":4,"birth_daa":"1","gate":{"utxoEntry":{"covenantId":id}}}}),"submitted").unwrap();
    store.mark_wallet_transaction(id, "confirmed").unwrap();
}
fn cell(tx: &str) -> Value {
    json!({"outpoint":{"transactionId":tx,"index":0},"asset":"kas","amount_raw":10000,"utxoEntry":{"amount":10000,"scriptPublicKey":{"version":0,"scriptPublicKey":"abcd"},"isCoinbase":false,"blockDaaScore":100}})
}
#[test]
fn restart_retains_frozen_outbox_and_stake_descriptor() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.sqlite3");
    let p = json!({"txid":"signed","inputs":[{"txid":"fund","index":0}],"signed":"abc"});
    {
        let s = Store::open(&db, None).unwrap();
        s.save_job("job", &manifest(), "discovered", None).unwrap();
        assert!(s.prepare_report("job", 0, &p).unwrap());
        assert!(!s.prepare_report("job", 0, &p).unwrap());
        assert!(
            s.prepare_report("job", 0, &json!({"different":true}))
                .is_err()
        );
        retain_descriptor(&s, "stake-origin");
        s.mark_submitted("job", 0, "signed").unwrap();
        s.close().unwrap();
    }
    let s = Store::open(&db, None).unwrap();
    assert_eq!(s.get_report("job", 0).unwrap().unwrap()["payload"], p);
    assert_eq!(s.submitted_reports().unwrap().len(), 1);
    assert_eq!(s.reserved_inputs().unwrap().len(), 1);
    assert!(s.mark_expired("job", 0).is_err());
    assert_eq!(s.prune_expired(2000000000).unwrap(), 0);
    assert_eq!(
        s.stake_descriptors().unwrap()[0]["gate"]["utxoEntry"]["covenantId"],
        "stake-origin"
    );
}
#[test]
fn wallet_and_report_reservations_share_one_guard() {
    let s = Store::open(std::path::Path::new(":memory:"), None).unwrap();
    s.save_job("job", &manifest(), "d", None).unwrap();
    let p = json!({"txid":"first","inputs":[{"txid":"fund","index":1}]});
    s.save_wallet_transaction(&p, "prepared").unwrap();
    assert!(
        s.prepare_report(
            "job",
            0,
            &json!({"txid":"second","inputs":[{"txid":"fund","index":1}]})
        )
        .is_err()
    );
    assert!(
        s.save_wallet_transaction(
            &json!({"txid":"third","inputs":[{"txid":"fund","index":1}]}),
            "prepared"
        )
        .is_err()
    );
    s.mark_wallet_transaction("first", "submitted").unwrap();
    assert!(s.mark_wallet_transaction("first", "expired").is_err());
    assert_eq!(s.reserved_inputs().unwrap().len(), 1);
}
#[test]
fn capacity_failure_rolls_back_entire_scan_and_cursor() {
    let s = Store::open(
        std::path::Path::new(":memory:"),
        Some(json!({"max_jobs":1})),
    )
    .unwrap();
    s.apply_scan(&json!({"cursor":"a","scan_anchors":["a"]}))
        .unwrap();
    let batch = json!({"cursor":"b","scan_anchors":["b"],"wallet_upserts":[cell("money")],"jobs":[{"job_id":"one","manifest":manifest(),"discovered_txid":"tx1"},{"job_id":"two","manifest":manifest(),"discovered_txid":"tx2"}]});
    assert!(s.apply_scan(&batch).is_err());
    assert_eq!(s.get_cursor().unwrap().as_deref(), Some("a"));
    assert_eq!(s.counts().unwrap()["jobs"], 0);
    assert!(s.wallet_cells().unwrap().is_empty());
}
#[test]
fn conservative_reorg_requires_unchanged_dependencies() {
    let s = Store::open(std::path::Path::new(":memory:"), None).unwrap();
    s.apply_scan(&json!({"cursor":"a","scan_anchors":["a"]}))
        .unwrap();
    s.apply_scan(&json!({"cursor":"b","scan_anchors":["b"]}))
        .unwrap();
    assert_eq!(s.recover_reorg("b", &["b".into()], "a").unwrap(), "a");
    s.apply_scan(&json!({"cursor":"c","scan_anchors":["c"],"wallet_upserts":[cell("fund")]}))
        .unwrap();
    assert!(s.recover_reorg("c", &["c".into()], "a").is_err());
    assert_eq!(s.get_cursor().unwrap().as_deref(), Some("c"));
}
#[test]
fn verified_reorg_keeps_signed_bytes_and_rejects_stale_proofs() {
    let s = Store::open(std::path::Path::new(":memory:"), None).unwrap();
    s.apply_scan(&json!({"cursor":"a","scan_anchors":["a"],"wallet_upserts":[cell("fund")]}))
        .unwrap();
    let p = json!({"txid":"signed","inputs":[{"txid":"fund","index":0}],"raw":"deadbeef"});
    s.save_wallet_transaction(&p, "submitted").unwrap();
    s.apply_scan(&json!({"cursor":"b","scan_anchors":["b"],"accepted_txids":["signed"],"wallet_spent":[{"transactionId":"fund","index":0}]})).unwrap();
    let stale = s.recovery_snapshot().unwrap();
    retain_descriptor(&s, "receipt");
    assert!(
        s.recover_reorg_verified(
            "b",
            &["b".into()],
            "a",
            &stale,
            &[cell("fund")],
            &["signed".into()]
        )
        .is_err()
    );
    let snapshot = s.recovery_snapshot().unwrap();
    s.recover_reorg_verified(
        "b",
        &["b".into()],
        "a",
        &snapshot,
        &[cell("fund")],
        &["signed".into()],
    )
    .unwrap();
    assert_eq!(s.wallet_cells().unwrap(), vec![cell("fund")]);
    let out = s
        .wallet_transactions(None)
        .unwrap()
        .into_iter()
        .find(|row| row["txid"] == "signed")
        .unwrap();
    assert_eq!(out["payload"], p);
    assert_eq!(out["status"], "submitted");
    assert_eq!(s.reserved_inputs().unwrap().len(), 1);
}
#[test]
fn failed_recovery_never_accepts_unknown_wallet_balances() {
    let s = Store::open(std::path::Path::new(":memory:"), None).unwrap();
    s.apply_scan(&json!({"cursor":"a","scan_anchors":["a"]}))
        .unwrap();
    s.apply_scan(&json!({"cursor":"b","scan_anchors":["b"]}))
        .unwrap();
    let snapshot = s.recovery_snapshot().unwrap();
    assert!(
        s.recover_reorg_verified("b", &["b".into()], "a", &snapshot, &[cell("invented")], &[])
            .is_err()
    );
    assert_eq!(s.recovery_snapshot().unwrap(), snapshot);
}
#[test]
fn schedule_uses_exact_exclusive_window() {
    let m = json!({"time":{"start":100,"end":400,"step":300,"window":300}});
    assert!(due_rounds(&m, 99).unwrap().is_empty());
    assert_eq!(due_rounds(&m, 100).unwrap(), vec![0]);
    assert_eq!(due_rounds(&m, 399).unwrap(), vec![0]);
    assert!(due_rounds(&m, 400).unwrap().is_empty());
}

#[test]
fn old_protocol_database_is_refused_without_modifying_its_contents() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("old.sqlite3");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE metadata(key TEXT PRIMARY KEY,value TEXT NOT NULL); INSERT INTO metadata VALUES('cursor','preserve');").unwrap();
    drop(db);
    let before = std::fs::read(&path).unwrap();
    assert!(Store::open(&path, None).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), before);
}
#[test]
fn wallet_and_report_count_and_byte_quotas_retain_signed_state() {
    let s = Store::open(
        std::path::Path::new(":memory:"),
        Some(json!({"max_reports":1})),
    )
    .unwrap();
    s.save_job("job", &manifest(), "origin", None).unwrap();
    let signed = json!({"txid":"reserved","inputs":[],"raw":"signed"});
    s.save_wallet_transaction(&signed, "submitted").unwrap();
    assert!(s.prepare_report("job", 0, &json!({"txid":"new"})).is_err());
    assert_eq!(s.wallet_transactions(None).unwrap()[0]["payload"], signed);
    let s = Store::open(
        std::path::Path::new(":memory:"),
        Some(json!({"max_wallet_bytes":20})),
    )
    .unwrap();
    assert!(s.import_wallet_cells(&[cell("oversize")]).is_err());
    assert!(s.wallet_cells().unwrap().is_empty());
}
#[test]
fn first_crossing_snapshot_is_frozen_and_rewound_on_verified_reorg() {
    let s = Store::open(std::path::Path::new(":memory:"), None).unwrap();
    s.apply_scan(&json!({"cursor":"a","scan_anchors":["a"],"scan_anchor_details":[{"anchor":"a","previous_anchor":"origin","accepted_at_ms":1799999990000_i64}],"now":1799999990,"jobs":[{"job_id":"job","manifest":manifest(),"discovered_txid":"jobtx","discovered_anchor":"a"}]})).unwrap();
    s.apply_scan(&json!({"cursor":"b","scan_anchors":["b"],"scan_anchor_details":[{"anchor":"b","previous_anchor":"a","accepted_at_ms":1800000000000_i64}],"now":1800000000})).unwrap();
    let jobs = s.jobs().unwrap();
    let snap = &jobs[0]["round_snapshots"]["0"];
    assert_eq!(snap["eligibility_anchor"], "a");
    assert_eq!(snap["crossing_anchor"], "b");
    assert_eq!(snap["snapshot_at_ms"], 1799999990000_i64);
    let token = s.recovery_snapshot().unwrap();
    s.recover_reorg_verified("b", &["b".into()], "a", &token, &[], &[])
        .unwrap();
    let jobs = s.jobs().unwrap();
    assert_eq!(jobs[0]["round_snapshots"], json!({}));
    assert_eq!(jobs[0]["snapshot_cursor"], "a");
}
#[test]
fn confirmed_signed_state_is_retained_until_its_confirmation_leaves_journal() {
    let s = Store::open(std::path::Path::new(":memory:"), None).unwrap();
    s.apply_scan(&json!({"cursor":"a","scan_anchors":["a"]}))
        .unwrap();
    s.save_job("job", &manifest(), "origin", None).unwrap();
    s.prepare_report("job", 0, &json!({"txid":"result","raw":"signed"}))
        .unwrap();
    s.mark_submitted("job", 0, "result").unwrap();
    s.apply_scan(&json!({"cursor":"b","scan_anchors":["b"],"accepted_txids":["result"]}))
        .unwrap();
    assert_eq!(s.prune_expired(2000000000).unwrap(), 0);
    assert!(s.get_report("job", 0).unwrap().is_some());
    let anchors = (0..256).map(|n| format!("chain-{n}")).collect::<Vec<_>>();
    s.apply_scan(&json!({"cursor":"chain-255","scan_anchors":anchors}))
        .unwrap();
    assert_eq!(s.prune_expired(2000000000).unwrap(), 1);
    assert!(s.get_report("job", 0).unwrap().is_none());
}

#[test]
fn status_inspection_never_creates_or_migrates_database_files() {
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("missing.sqlite3");
    assert!(Store::read_status(&missing).is_err());
    assert!(!missing.exists());
    let path = tmp.path().join("status.sqlite3");
    let store = Store::open(&path, None).unwrap();
    store.set_cursor("keep").unwrap();
    store.save_job("job", &manifest(), "origin", None).unwrap();
    store.close().unwrap();
    let before = std::fs::read(&path).unwrap();
    let status = Store::read_status(&path).unwrap();
    assert_eq!(status["cursor"], "keep");
    assert_eq!(status["counts"]["jobs"], 1);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    // SQLite may open existing WAL sidecars read-only; inspection never creates
    // or migrates the database itself or a missing database.
}

#[test]
fn unchanged_confirmations_keep_first_anchor_and_dependency_epoch() {
    let store = Store::open(std::path::Path::new(":memory:"), None).unwrap();
    store
        .apply_scan(&json!({"cursor":"a","scan_anchors":["a"]}))
        .unwrap();
    store
        .save_wallet_transaction(
            &json!({"txid":"signed","inputs":[{"txid":"fund","index":0}]}),
            "submitted",
        )
        .unwrap();
    store
        .apply_scan(&json!({"cursor":"b","scan_anchors":["b"],"accepted_txids":["signed"]}))
        .unwrap();
    let before = store.recovery_snapshot().unwrap();
    store
        .apply_scan(
            &json!({"cursor":"c","scan_anchors":["c"],"accepted_txids":["signed","unrelated"]}),
        )
        .unwrap();
    let after = store.recovery_snapshot().unwrap();
    assert_eq!(before["epoch"], after["epoch"]);
    let marker = after["metadata"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["key"] == "outbox_confirmation_anchors")
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(marker["value"].as_str().unwrap()).unwrap()["signed"],
        "b"
    );
}

#[test]
fn removed_confirmation_with_unknown_inputs_restores_immutable_reservations() {
    let store = Store::open(std::path::Path::new(":memory:"), None).unwrap();
    store
        .apply_scan(&json!({"cursor":"a","scan_anchors":["a"]}))
        .unwrap();
    let frozen =
        json!({"txid":"signed","inputs":[{"txid":"fund","index":0}],"signature":"preserve"});
    store.save_wallet_transaction(&frozen, "submitted").unwrap();
    store
        .apply_scan(&json!({"cursor":"b","scan_anchors":["b"],"accepted_txids":["signed"]}))
        .unwrap();
    assert!(store.reserved_inputs().unwrap().is_empty());
    let snapshot = store.recovery_snapshot().unwrap();
    // No independent input proof is available. This must retain funding rather
    // than treating the old confirmed status as proof on the replacement branch.
    store
        .recover_reorg_verified("b", &["b".into()], "a", &snapshot, &[], &[])
        .unwrap();
    let transactions = store.wallet_transactions(None).unwrap();
    assert_eq!(transactions[0]["status"], "submitted");
    assert_eq!(transactions[0]["payload"], frozen);
    assert_eq!(store.reserved_inputs().unwrap().len(), 1);
    assert_eq!(store.prune_expired(2000000000).unwrap(), 0);
    assert_eq!(
        store.wallet_transactions(None).unwrap()[0]["payload"],
        frozen
    );
}

#[test]
fn paid_preparation_rejects_reorganized_origin_without_discarding_frozen_answer() {
    let store = Store::open(std::path::Path::new(":memory:"), None).unwrap();
    let compiler = std::env::var_os("ORACLE_NODE_COMPILER")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| concat!(env!("CARGO_MANIFEST_DIR"), "/bin/silverc").into());
    let (manifest, tx, id, _) = attested_job::job(1800000000, 22, &compiler).unwrap();
    let ancestor = "11".repeat(32);
    store
        .apply_scan(&json!({"cursor":ancestor,"scan_anchors":[ancestor]}))
        .unwrap();
    let anchor = "22".repeat(32);
    let head = oracle_node::governance::genesis_head(&manifest, &id, &tx).unwrap();
    store.apply_scan(&json!({"cursor":anchor,"scan_anchors":[anchor],"accepted_txids":[id],"jobs":[{"job_id":id,"manifest":manifest,"discovered_txid":id,"discovered_anchor":anchor}],"reward_updates":[{"payment_id":id,"txid":id,"anchor":anchor,"previous":null,"next":head}]})).unwrap();
    let expected = store.jobs().unwrap().remove(0);
    let payload = json!({"txid":"88".repeat(32),"inputs":[{"txid":"fund","index":0}],"reward_payment_id":id,"reward_node_key":"44".repeat(32),"reward_answer":{"round":0},"transaction":{"payload":"abcd","outputs":[{},{},{}]},"envelope":{}});
    assert!(
        store
            .prepare_paid_report(&id, 0, &expected, &payload)
            .unwrap()
    );
    let db_snapshot = store.recovery_snapshot().unwrap();
    store
        .recover_reorg_verified(
            &anchor,
            std::slice::from_ref(&anchor),
            &ancestor,
            &db_snapshot,
            &[],
            &[],
        )
        .unwrap();
    assert!(
        store
            .prepare_paid_report(&id, 0, &expected, &payload)
            .is_err()
    );
    assert_eq!(
        store.get_report(&id, 0).unwrap().unwrap()["payload"],
        payload
    );
    assert_eq!(store.reserved_inputs().unwrap().len(), 1);
}

#[test]
fn noop_pruning_does_not_force_a_wal_checkpoint() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("wal.sqlite3");
    let store = Store::open(&path, None).unwrap();
    store
        .save_wallet_transaction(
            &json!({"txid":"unknown","inputs":[{"txid":"fund","index":0}]}),
            "submitted",
        )
        .unwrap();
    let wal = path.with_extension("sqlite3-wal");
    let before = std::fs::metadata(&wal).unwrap().len();
    assert!(before > 0);
    assert_eq!(store.prune_expired(2000000000).unwrap(), 0);
    assert_eq!(std::fs::metadata(wal).unwrap().len(), before);
}

#[test]
fn unmarked_rpc_confirmation_with_unknown_inputs_is_reserved_after_verified_reorg() {
    let store = Store::open(std::path::Path::new(":memory:"), None).unwrap();
    store
        .apply_scan(&json!({"cursor":"a","scan_anchors":["a"]}))
        .unwrap();
    store
        .apply_scan(&json!({"cursor":"b","scan_anchors":["b"]}))
        .unwrap();
    let frozen =
        json!({"txid":"signed","inputs":[{"txid":"fund","index":0}],"signature":"preserve"});
    store.save_wallet_transaction(&frozen, "submitted").unwrap();
    // Confirmation from the RPC checker has not yet been witnessed in a scan.
    store
        .mark_wallet_transaction("signed", "confirmed")
        .unwrap();
    assert!(store.reserved_inputs().unwrap().is_empty());
    let snapshot = store.recovery_snapshot().unwrap();
    store
        .recover_reorg_verified("b", &["b".into()], "a", &snapshot, &[], &[])
        .unwrap();
    let transactions = store.wallet_transactions(None).unwrap();
    assert_eq!(transactions[0]["status"], "submitted");
    assert_eq!(transactions[0]["payload"], frozen);
    assert_eq!(store.reserved_inputs().unwrap().len(), 1);
}
