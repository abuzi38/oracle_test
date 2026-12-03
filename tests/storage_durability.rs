use oracle_node::storage::{Store, due_rounds};
use serde_json::{Value, json};

fn retain_descriptor(store: &Store, id: &str) {
    store.save_wallet_transaction(&json!({"txid":id,"inputs":[],"stake_state":{"protocol":5,"amount_raw":"700000000000","birth_daa":"1","gate":{"utxoEntry":{"covenantId":id}}}}),"submitted").unwrap();
    store.mark_wallet_transaction(id, "confirmed").unwrap();
}
fn cell(tx: &str) -> Value {
    json!({"outpoint":{"transactionId":tx,"index":0},"asset":"kas","amount_raw":10000,"utxoEntry":{"amount":10000,"scriptPublicKey":{"version":0,"scriptPublicKey":"abcd"},"isCoinbase":false,"blockDaaScore":100}})
}
#[test]
fn restart_retains_frozen_outbox_and_stake_descriptor() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("attested-v4.sqlite3");
    let frozen = json!({"txid":"signed","inputs":[{"txid":"fund","index":0}],"raw":"immutable"});
    {
        let s = Store::open(&path, None).unwrap();
        assert!(s.save_wallet_transaction(&frozen, "prepared").unwrap());
        assert!(!s.save_wallet_transaction(&frozen, "prepared").unwrap());
        assert!(
            s.save_wallet_transaction(&json!({"txid":"signed","changed":true}), "prepared")
                .is_err()
        );
        s.mark_wallet_transaction("signed", "submitted").unwrap();
        retain_descriptor(&s, "stake-origin");
    }
    let s = Store::open(&path, None).unwrap();
    assert_eq!(
        s.wallet_transactions(None)
            .unwrap()
            .iter()
            .find(|r| r["txid"] == "signed")
            .unwrap()["payload"],
        frozen
    );
    assert!(s.reserved_inputs().unwrap().contains(&("fund".into(), 0)));
    s.prune_expired(2_000_000_000).unwrap();
    assert!(s.reserved_inputs().unwrap().contains(&("fund".into(), 0)));
    assert_eq!(
        s.v5_stake_descriptors().unwrap()[0]["gate"]["utxoEntry"]["covenantId"],
        "stake-origin"
    );
}
#[test]
fn wallet_and_fifty_reservations_share_one_guard() {
    let s = Store::open(std::path::Path::new(":memory:"), None).unwrap();
    let job = "11".repeat(32);
    let node = "22".repeat(32);
    let tx = "33".repeat(32);
    let anchor = "aa".repeat(32);
    s.apply_scan(&json!({"cursor":anchor,"scan_anchors":[anchor],"accepted_txids":[tx],"fifty_updates":[{"job_id":job,"txid":tx,"anchor":anchor,"status":"ready","record":{"manifest":{"profile":"oracle-fifty-atomic/2"},"job":{"outpoint":{"transactionId":tx,"index":0}}}}]})).unwrap();
    s.save_fifty_observation(&job, &node, &json!({"selected_value":"1"}))
        .unwrap();
    let head = json!({"transactionId":tx,"index":0});
    let p = json!({"txid":"first","inputs":[{"txid":"fund","index":1}]});
    s.save_wallet_transaction(&p, "prepared").unwrap();
    assert!(
        s.prepare_fifty_admission(
            &job,
            &node,
            &head,
            &json!({"txid":"44".repeat(32),"inputs":[{"txid":"fund","index":1}]})
        )
        .is_err()
    );
    let p = json!({"txid":"55".repeat(32),"inputs":[{"txid":"other","index":0}]});
    s.prepare_fifty_admission(&job, &node, &head, &p).unwrap();
    assert!(
        s.save_wallet_transaction(
            &json!({"txid":"fourth","inputs":[{"txid":"other","index":0}]}),
            "prepared"
        )
        .is_err()
    );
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
    let record = json!({"manifest":{"profile":"oracle-fifty-atomic/2"}});
    let batch = json!({"cursor":"b","scan_anchors":["b"],"wallet_upserts":[cell("money")],"accepted_txids":["tx1","tx2"],"fifty_updates":[{"job_id":"one","record":record,"txid":"tx1","anchor":"b","status":"ready"},{"job_id":"two","record":record,"txid":"tx2","anchor":"b","status":"ready"}]});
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
    let signed = json!({"txid":"reserved","inputs":[],"raw":"signed"});
    s.save_wallet_transaction(&signed, "submitted").unwrap();
    assert!(
        s.save_wallet_transaction(&json!({"txid":"new","inputs":[]}), "prepared")
            .is_err()
    );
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
fn fifty_head_is_frozen_and_rewound_on_verified_reorg() {
    let s = Store::open(std::path::Path::new(":memory:"), None).unwrap();
    let a = "aa".repeat(32);
    let b = "bb".repeat(32);
    let tx = "33".repeat(32);
    let close = "44".repeat(32);
    let initial = json!({"manifest":{"profile":"oracle-fifty-atomic/2"},"job":{"outpoint":{"transactionId":tx,"index":0}},"median":"1.23"});
    s.apply_scan(&json!({"cursor":a,"scan_anchors":[a],"accepted_txids":[tx],"fifty_updates":[{"job_id":"11".repeat(32),"txid":tx,"anchor":a,"status":"ready","record":initial}]})).unwrap();
    let mut terminal = initial.clone();
    terminal["median"] = json!("2.34");
    s.apply_scan(&json!({"cursor":b,"scan_anchors":[b],"accepted_txids":[close],"fifty_updates":[{"job_id":"11".repeat(32),"txid":close,"anchor":b,"status":"closed","record":terminal}]})).unwrap();
    let proof = s.recovery_snapshot().unwrap();
    s.recover_reorg_verified(&b, std::slice::from_ref(&b), &a, &proof, &[], &[])
        .unwrap();
    assert_eq!(
        s.fifty_job(&"11".repeat(32)).unwrap().unwrap()["record"],
        initial
    );
    assert_eq!(
        s.fifty_job(&"11".repeat(32)).unwrap().unwrap()["status"],
        "ready"
    );
}
#[test]
fn confirmed_signed_state_is_retained_until_its_confirmation_leaves_journal() {
    let s = Store::open(std::path::Path::new(":memory:"), None).unwrap();
    s.apply_scan(&json!({"cursor":"a","scan_anchors":["a"]}))
        .unwrap();
    s.save_wallet_transaction(
        &json!({"txid":"result","inputs":[],"raw":"signed"}),
        "submitted",
    )
    .unwrap();
    s.apply_scan(&json!({"cursor":"b","scan_anchors":["b"],"accepted_txids":["result"]}))
        .unwrap();
    assert_eq!(s.prune_expired(2000000000).unwrap(), 0);
    assert_eq!(s.wallet_transactions(None).unwrap().len(), 1);
    let anchors = (0..256).map(|n| format!("chain-{n}")).collect::<Vec<_>>();
    s.apply_scan(&json!({"cursor":"chain-255","scan_anchors":anchors}))
        .unwrap();
    s.prune_expired(2000000000).unwrap();
    assert!(s.wallet_transactions(None).unwrap().is_empty());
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
    store
        .save_wallet_transaction(&json!({"txid":"saved","inputs":[]}), "prepared")
        .unwrap();
    store.close().unwrap();
    let before = std::fs::read(&path).unwrap();
    let status = Store::read_status(&path).unwrap();
    assert_eq!(status["cursor"], "keep");
    assert_eq!(status["counts"]["wallet_transactions"], 1);
    assert_eq!(status["counts"]["fifty_jobs"], 0);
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
fn repeated_empty_ingestion_preserves_signed_state_and_wal_size() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("idle.sqlite3");
    let store = Store::open(&path, None).unwrap();
    store
        .apply_scan(&json!({"cursor":"tip","scan_anchors":["tip"]}))
        .unwrap();
    store
        .save_wallet_transaction(
            &json!({"txid":"unknown","inputs":[{"txid":"fund","index":0}],"raw":"immutable"}),
            "submitted",
        )
        .unwrap();
    let before = store.recovery_snapshot().unwrap();
    let wal = path.with_extension("sqlite3-wal");
    let wal_bytes = std::fs::metadata(&wal).unwrap().len();
    for _ in 0..32 {
        store
            .apply_scan(&json!({"cursor":"tip","scan_anchors":[],"scan_anchor_details":[]}))
            .unwrap();
        store.prune_expired(2_000_000_000).unwrap();
    }
    assert_eq!(store.recovery_snapshot().unwrap(), before);
    assert_eq!(std::fs::metadata(wal).unwrap().len(), wal_bytes);
    assert!(
        store
            .reserved_inputs()
            .unwrap()
            .contains(&("fund".into(), 0))
    );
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
